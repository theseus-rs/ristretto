use super::test_instruction;
use crate::ConstantPool;
use crate::attributes::{ArrayType, Instruction, LookupSwitch, TableSwitch};
use crate::byte_reader::ByteReader;
use crate::error::Error::{InvalidInstruction, InvalidWideInstruction};
use crate::error::Result;
use indexmap::IndexMap;
use indoc::indoc;
use std::io::Cursor;

#[test]
fn test_ifeq() -> Result<()> {
    let instruction = Instruction::Ifeq(42);
    let code = 153;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifeq 42", instruction.to_string());
    assert_eq!(
        "ifeq 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ifne() -> Result<()> {
    let instruction = Instruction::Ifne(42);
    let code = 154;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifne 42", instruction.to_string());
    assert_eq!(
        "ifne 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iflt() -> Result<()> {
    let instruction = Instruction::Iflt(42);
    let code = 155;
    let expected_bytes = [code, 0, 42];

    assert_eq!("iflt 42", instruction.to_string());
    assert_eq!(
        "iflt 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ifge() -> Result<()> {
    let instruction = Instruction::Ifge(42);
    let code = 156;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifge 42", instruction.to_string());
    assert_eq!(
        "ifge 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ifgt() -> Result<()> {
    let instruction = Instruction::Ifgt(42);
    let code = 157;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifgt 42", instruction.to_string());
    assert_eq!(
        "ifgt 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ifle() -> Result<()> {
    let instruction = Instruction::Ifle(42);
    let code = 158;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifle 42", instruction.to_string());
    assert_eq!(
        "ifle 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_icmpeq() -> Result<()> {
    let instruction = Instruction::If_icmpeq(42);
    let code = 159;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_icmpeq 42", instruction.to_string());
    assert_eq!(
        "if_icmpeq 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_icmpne() -> Result<()> {
    let instruction = Instruction::If_icmpne(42);
    let code = 160;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_icmpne 42", instruction.to_string());
    assert_eq!(
        "if_icmpne 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_icmplt() -> Result<()> {
    let instruction = Instruction::If_icmplt(42);
    let code = 161;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_icmplt 42", instruction.to_string());
    assert_eq!(
        "if_icmplt 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_icmpge() -> Result<()> {
    let instruction = Instruction::If_icmpge(42);
    let code = 162;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_icmpge 42", instruction.to_string());
    assert_eq!(
        "if_icmpge 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_icmpgt() -> Result<()> {
    let instruction = Instruction::If_icmpgt(42);
    let code = 163;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_icmpgt 42", instruction.to_string());
    assert_eq!(
        "if_icmpgt 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_icmple() -> Result<()> {
    let instruction = Instruction::If_icmple(42);
    let code = 164;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_icmple 42", instruction.to_string());
    assert_eq!(
        "if_icmple 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_acmpeq() -> Result<()> {
    let instruction = Instruction::If_acmpeq(42);
    let code = 165;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_acmpeq 42", instruction.to_string());
    assert_eq!(
        "if_acmpeq 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_if_acmpne() -> Result<()> {
    let instruction = Instruction::If_acmpne(42);
    let code = 166;
    let expected_bytes = [code, 0, 42];

    assert_eq!("if_acmpne 42", instruction.to_string());
    assert_eq!(
        "if_acmpne 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_goto() -> Result<()> {
    let instruction = Instruction::Goto(42);
    let code = 167;
    let expected_bytes = [code, 0, 42];

    assert_eq!("goto 42", instruction.to_string());
    assert_eq!(
        "goto 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_jsr() -> Result<()> {
    let instruction = Instruction::Jsr(42);
    let code = 168;
    let expected_bytes = [code, 0, 42];

    assert_eq!("jsr 42", instruction.to_string());
    assert_eq!(
        "jsr 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ret() -> Result<()> {
    let instruction = Instruction::Ret(42);
    let code = 169;
    let expected_bytes = [code, 42];

    assert_eq!("ret 42", instruction.to_string());
    assert_eq!(
        "ret 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_tableswitch() -> Result<()> {
    let instruction = Instruction::Tableswitch(Box::new(TableSwitch {
        default: 42,
        low: 1,
        high: 2,
        offsets: vec![3, 4],
    }));
    let code = 170;
    let expected_bytes = [
        170, 0, 0, 0, 0, 0, 0, 42, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4,
    ];

    let expected = indoc! {"
        tableswitch { // 1 to 2
                           1: 3
                           2: 4
                     default: 42
                }"};
    assert_eq!(expected, instruction.to_string());
    assert_eq!(
        expected,
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_tableswitch_to_bytes_invalid_operands() {
    for (low, high, offsets) in [
        (2, 1, vec![]),
        (1, 2, vec![0]),
        (1, 1, vec![0, 0]),
        (i32::MIN, i32::MAX, vec![]),
    ] {
        let instruction = Instruction::Tableswitch(Box::new(TableSwitch {
            default: 0,
            low,
            high,
            offsets,
        }));
        assert!(matches!(
            instruction.to_bytes(&mut Cursor::new(Vec::new())),
            Err(InvalidInstruction(170))
        ));
    }
}

#[test]
fn test_tableswitch_boundary_round_trip() -> Result<()> {
    for key in [i32::MIN, i32::MAX] {
        let instruction = Instruction::Tableswitch(Box::new(TableSwitch {
            default: -1,
            low: key,
            high: key,
            offsets: vec![0],
        }));
        let mut bytes = Cursor::new(Vec::new());
        instruction.to_bytes(&mut bytes)?;
        assert_eq!(
            instruction,
            Instruction::from_bytes(&mut ByteReader::new(bytes.get_ref()))?
        );
    }
    Ok(())
}

#[test]
fn test_lookupswitch() -> Result<()> {
    let instruction = Instruction::Lookupswitch(Box::new(LookupSwitch {
        default: 42,
        pairs: IndexMap::from([(1, 2)]),
    }));
    let code = 171;
    let expected_bytes = [
        171, 0, 0, 0, 0, 0, 0, 42, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2,
    ];

    let expected = indoc! {"
        lookupswitch { // 1
                           1: 2
                     default: 42
                }"};
    assert_eq!(expected, instruction.to_string());
    assert_eq!(
        expected,
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lookupswitch_to_bytes_unordered_keys() {
    let instruction = Instruction::Lookupswitch(Box::new(LookupSwitch {
        default: 0,
        pairs: IndexMap::from([(2, 0), (1, 0)]),
    }));
    assert!(matches!(
        instruction.to_bytes(&mut Cursor::new(Vec::new())),
        Err(InvalidInstruction(171))
    ));
}

#[test]
fn test_lookupswitch_ordered_keys_round_trip() -> Result<()> {
    let instruction = Instruction::Lookupswitch(Box::new(LookupSwitch {
        default: -1,
        pairs: IndexMap::from([(i32::MIN, 0), (0, 1), (i32::MAX, 2)]),
    }));
    let mut bytes = Cursor::new(Vec::new());
    instruction.to_bytes(&mut bytes)?;
    assert_eq!(
        instruction,
        Instruction::from_bytes(&mut ByteReader::new(bytes.get_ref()))?
    );
    Ok(())
}

#[test]
fn test_ireturn() -> Result<()> {
    let instruction = Instruction::Ireturn;
    let code = 172;
    let expected_bytes = [code];

    assert_eq!("ireturn", instruction.to_string());
    assert_eq!(
        "ireturn",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lreturn() -> Result<()> {
    let instruction = Instruction::Lreturn;
    let code = 173;
    let expected_bytes = [code];

    assert_eq!("lreturn", instruction.to_string());
    assert_eq!(
        "lreturn",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_freturn() -> Result<()> {
    let instruction = Instruction::Freturn;
    let code = 174;
    let expected_bytes = [code];

    assert_eq!("freturn", instruction.to_string());
    assert_eq!(
        "freturn",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dreturn() -> Result<()> {
    let instruction = Instruction::Dreturn;
    let code = 175;
    let expected_bytes = [code];

    assert_eq!("dreturn", instruction.to_string());
    assert_eq!(
        "dreturn",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_areturn() -> Result<()> {
    let instruction = Instruction::Areturn;
    let code = 176;
    let expected_bytes = [code];

    assert_eq!("areturn", instruction.to_string());
    assert_eq!(
        "areturn",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_return() -> Result<()> {
    let instruction = Instruction::Return;
    let code = 177;
    let expected_bytes = [code];

    assert_eq!("return", instruction.to_string());
    assert_eq!(
        "return",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_getstatic() -> Result<()> {
    let instruction = Instruction::Getstatic(42);
    let code = 178;
    let expected_bytes = [code, 0, 42];

    assert_eq!("getstatic #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let field_index = constant_pool.add_field_ref(class_index, "x", "I")?;
    assert_eq!(
        "getstatic #6 // Field Foo.x",
        Instruction::Getstatic(field_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(
        1,
        Instruction::Getstatic(field_index).stack_delta(&constant_pool)?
    );
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_putstatic() -> Result<()> {
    let instruction = Instruction::Putstatic(42);
    let code = 179;
    let expected_bytes = [code, 0, 42];

    assert_eq!("putstatic #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let field_index = constant_pool.add_field_ref(class_index, "x", "I")?;
    assert_eq!(
        "putstatic #6 // Field Foo.x",
        Instruction::Putstatic(field_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(
        -1,
        Instruction::Putstatic(field_index).stack_delta(&constant_pool)?
    );
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_getfield() -> Result<()> {
    let instruction = Instruction::Getfield(42);
    let code = 180;
    let expected_bytes = [code, 0, 42];

    assert_eq!("getfield #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let field_index = constant_pool.add_field_ref(class_index, "x", "I")?;
    assert_eq!(
        "getfield #6 // Field Foo.x",
        Instruction::Getfield(field_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(
        0,
        Instruction::Getfield(field_index).stack_delta(&constant_pool)?
    );
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_putfield() -> Result<()> {
    let instruction = Instruction::Putfield(42);
    let code = 181;
    let expected_bytes = [code, 0, 42];

    assert_eq!("putfield #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let field_index = constant_pool.add_field_ref(class_index, "x", "I")?;
    assert_eq!(
        "putfield #6 // Field Foo.x",
        Instruction::Putfield(field_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(
        -2,
        Instruction::Putfield(field_index).stack_delta(&constant_pool)?
    );
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_invokevirtual() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let method_index = constant_pool.add_method_ref(class_index, "x", "(IJ)V")?;
    let instruction = Instruction::Invokevirtual(method_index);
    let code = 182;
    let expected_bytes = [code, 0, 6];

    assert_eq!("invokevirtual #6", instruction.to_string());
    assert_eq!(
        "invokevirtual #6 // Method Foo.x(IJ)V",
        Instruction::Invokevirtual(method_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(-4, instruction.stack_delta(&constant_pool)?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_invokespecial() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let method_index = constant_pool.add_method_ref(class_index, "x", "(IJ)V")?;
    let instruction = Instruction::Invokespecial(method_index);
    let code = 183;
    let expected_bytes = [code, 0, 6];

    assert_eq!("invokespecial #6", instruction.to_string());
    assert_eq!(
        "invokespecial #6 // Method Foo.x(IJ)V",
        Instruction::Invokespecial(method_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(-4, instruction.stack_delta(&constant_pool)?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_invokestatic() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let method_index = constant_pool.add_method_ref(class_index, "x", "(IJ)V")?;
    let instruction = Instruction::Invokestatic(method_index);
    let code = 184;
    let expected_bytes = [code, 0, 6];

    assert_eq!("invokestatic #6", instruction.to_string());
    assert_eq!(
        "invokestatic #6 // Method Foo.x(IJ)V",
        Instruction::Invokestatic(method_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(-3, instruction.stack_delta(&constant_pool)?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_invokeinterface() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;
    let method_index = constant_pool.add_interface_method_ref(class_index, "x", "(IJ)V")?;
    let instruction = Instruction::Invokeinterface(method_index, 4);
    let code = 185;
    let expected_bytes = [code, 0, 6, 4, 0];

    assert_eq!("invokeinterface #6, 4", instruction.to_string());
    assert_eq!(
        "invokeinterface #6, 4 // Interface method Foo.x(IJ)V",
        Instruction::Invokeinterface(method_index, 4).to_formatted_string(&constant_pool)?
    );
    assert_eq!(-4, instruction.stack_delta(&constant_pool)?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_invokeinterface_error() {
    let bytes: [u8; 5] = [185, 0, 42, 3, 1];
    assert_eq!(
        Instruction::from_bytes(&mut ByteReader::new(&bytes)),
        Err(InvalidInstruction(185))
    );
}

#[test]
fn test_invokedynamic() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let method_index = constant_pool.add_invoke_dynamic(0, "x", "(IJ)V")?;
    let instruction = Instruction::Invokedynamic(method_index);
    let code = 186;
    let [hi, lo] = method_index.to_be_bytes();
    let expected_bytes = [code, hi, lo, 0, 0];

    assert_eq!(
        format!("invokedynamic #{method_index}"),
        instruction.to_string()
    );
    assert_eq!(
        format!("invokedynamic #{method_index} // InvokeDynamic #0:x:(IJ)V"),
        instruction.to_formatted_string(&constant_pool)?
    );
    assert_eq!(-3, instruction.stack_delta(&constant_pool)?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_invoke_stack_delta_long_double_return() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("Foo")?;

    // Static method returning a long: pops 1 int param, pushes 2 (long)
    let method_index = constant_pool.add_method_ref(class_index, "j", "(I)J")?;
    let instruction = Instruction::Invokestatic(method_index);
    assert_eq!(1, instruction.stack_delta(&constant_pool)?);

    // Virtual method returning a double: pops receiver + 1 int, pushes 2 (double)
    let method_index = constant_pool.add_method_ref(class_index, "d", "(I)D")?;
    let instruction = Instruction::Invokevirtual(method_index);
    assert_eq!(0, instruction.stack_delta(&constant_pool)?);

    // Static method with a double parameter and reference return: pops 2 (double), pushes 1
    let method_index = constant_pool.add_method_ref(class_index, "s", "(D)Ljava/lang/String;")?;
    let instruction = Instruction::Invokestatic(method_index);
    assert_eq!(-1, instruction.stack_delta(&constant_pool)?);

    // Static method with no parameters returning a reference: pushes 1
    let method_index = constant_pool.add_method_ref(class_index, "o", "()Ljava/lang/Object;")?;
    let instruction = Instruction::Invokestatic(method_index);
    assert_eq!(1, instruction.stack_delta(&constant_pool)?);

    // Interface method with a double parameter returning a long: pops receiver + 2 (double),
    // pushes 2 (long)
    let method_index = constant_pool.add_interface_method_ref(class_index, "i", "(D)J")?;
    let instruction = Instruction::Invokeinterface(method_index, 3);
    assert_eq!(-1, instruction.stack_delta(&constant_pool)?);

    // Invokedynamic returning a double with long parameter: pops 2 (long), pushes 2 (double)
    let invoke_dynamic_index = constant_pool.add_invoke_dynamic(0, "y", "(J)D")?;
    let instruction = Instruction::Invokedynamic(invoke_dynamic_index);
    assert_eq!(0, instruction.stack_delta(&constant_pool)?);

    Ok(())
}

#[test]
fn test_invokedynamic_error_byte_3() {
    let bytes: [u8; 5] = [186, 0, 42, 1, 0];
    assert_eq!(
        Instruction::from_bytes(&mut ByteReader::new(&bytes)),
        Err(InvalidInstruction(186))
    );
}

#[test]
fn test_invokedynamic_error_byte_4() {
    let bytes: [u8; 5] = [186, 0, 42, 0, 1];
    assert_eq!(
        Instruction::from_bytes(&mut ByteReader::new(&bytes)),
        Err(InvalidInstruction(186))
    );
}

#[test]
fn test_new() -> Result<()> {
    let instruction = Instruction::New(42);
    let code = 187;
    let expected_bytes = [code, 0, 42];

    assert_eq!("new #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    assert_eq!(
        "new #2 // Class java/lang/Object",
        Instruction::New(class_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_newarray() -> Result<()> {
    let instruction = Instruction::Newarray(ArrayType::Boolean);
    let code = 188;
    let expected_bytes = [code, 4];

    assert_eq!("newarray boolean", instruction.to_string());
    assert_eq!(
        "newarray boolean",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_anewarray() -> Result<()> {
    let instruction = Instruction::Anewarray(42);
    let code = 189;
    let expected_bytes = [code, 0, 42];

    assert_eq!("anewarray #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Integer")?;
    assert_eq!(
        "anewarray #2 // Class java/lang/Integer",
        Instruction::Anewarray(class_index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_arraylength() -> Result<()> {
    let instruction = Instruction::Arraylength;
    let code = 190;
    let expected_bytes = [code];

    assert_eq!("arraylength", instruction.to_string());
    assert_eq!(
        "arraylength",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_athrow() -> Result<()> {
    let instruction = Instruction::Athrow;
    let code = 191;
    let expected_bytes = [code];

    assert_eq!("athrow", instruction.to_string());
    assert_eq!(
        "athrow",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert!(instruction.stack_delta(&ConstantPool::new()).is_err());
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_checkcast() -> Result<()> {
    let instruction = Instruction::Checkcast(42);
    let code = 192;
    let expected_bytes = [code, 0, 42];

    assert_eq!("checkcast #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_class("Foo")?;
    assert_eq!(
        "checkcast #2 // Class Foo",
        Instruction::Checkcast(index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_instanceof() -> Result<()> {
    let instruction = Instruction::Instanceof(42);
    let code = 193;
    let expected_bytes = [code, 0, 42];

    assert_eq!("instanceof #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_class("Foo")?;
    assert_eq!(
        "instanceof #2 // Class Foo",
        Instruction::Instanceof(index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_monitorenter() -> Result<()> {
    let instruction = Instruction::Monitorenter;
    let code = 194;
    let expected_bytes = [code];

    assert_eq!("monitorenter", instruction.to_string());
    assert_eq!(
        "monitorenter",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_monitorexit() -> Result<()> {
    let instruction = Instruction::Monitorexit;
    let code = 195;
    let expected_bytes = [code];

    assert_eq!("monitorexit", instruction.to_string());
    assert_eq!(
        "monitorexit",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_wide() -> Result<()> {
    assert_eq!(196, Instruction::Wide.code());
    assert_eq!("wide", Instruction::Wide.to_string());
    assert_eq!(
        "wide",
        Instruction::Wide.to_formatted_string(&ConstantPool::new())?
    );
    Ok(())
}

#[test]
fn test_multianewarray() -> Result<()> {
    let instruction = Instruction::Multianewarray(42, 3);
    let code = 197;
    let expected_bytes = [code, 0, 42, 3];

    assert_eq!("multianewarray #42, 3", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("[[[Ljava/lang/String;")?;
    assert_eq!(
        "multianewarray #2, 3 // Class [[[Ljava/lang/String;",
        Instruction::Multianewarray(class_index, 3).to_formatted_string(&constant_pool)?
    );
    assert_eq!(
        -2,
        Instruction::Multianewarray(class_index, 3).stack_delta(&constant_pool)?
    );
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ifnull() -> Result<()> {
    let instruction = Instruction::Ifnull(42);
    let code = 198;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifnull 42", instruction.to_string());
    assert_eq!(
        "ifnull 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ifnonnull() -> Result<()> {
    let instruction = Instruction::Ifnonnull(42);
    let code = 199;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ifnonnull 42", instruction.to_string());
    assert_eq!(
        "ifnonnull 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_goto_w() -> Result<()> {
    let instruction = Instruction::Goto_w(42);
    let code = 200;
    let expected_bytes = [code, 0, 0, 0, 42];

    assert_eq!("goto_w 42", instruction.to_string());
    assert_eq!(
        "goto_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_jsr_w() -> Result<()> {
    let instruction = Instruction::Jsr_w(42);
    let code = 201;
    let expected_bytes = [code, 0, 0, 0, 42];

    assert_eq!("jsr_w 42", instruction.to_string());
    assert_eq!(
        "jsr_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_breakpoint() -> Result<()> {
    let instruction = Instruction::Breakpoint;
    let code = 202;
    let expected_bytes = [code];

    assert_eq!("breakpoint", instruction.to_string());
    assert_eq!(
        "breakpoint",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert!(instruction.stack_delta(&ConstantPool::new()).is_err());
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_impdep1() -> Result<()> {
    let instruction = Instruction::Impdep1;
    let code = 254;
    let expected_bytes = [code];

    assert_eq!("impdep1", instruction.to_string());
    assert_eq!(
        "impdep1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert!(instruction.stack_delta(&ConstantPool::new()).is_err());
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_impdep2() -> Result<()> {
    let instruction = Instruction::Impdep2;
    let code = 255;
    let expected_bytes = [code];

    assert_eq!("impdep2", instruction.to_string());
    assert_eq!(
        "impdep2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert!(instruction.stack_delta(&ConstantPool::new()).is_err());
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

// Wide instructions

#[test]
fn test_iload_w() -> Result<()> {
    let instruction = Instruction::Iload_w(42);
    let wide_code = 196;
    let code = 21;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("iload_w 42", instruction.to_string());
    assert_eq!(
        "iload_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_lload_w() -> Result<()> {
    let instruction = Instruction::Lload_w(42);
    let wide_code = 196;
    let code = 22;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("lload_w 42", instruction.to_string());
    assert_eq!(
        "lload_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_fload_w() -> Result<()> {
    let instruction = Instruction::Fload_w(42);
    let wide_code = 196;
    let code = 23;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("fload_w 42", instruction.to_string());
    assert_eq!(
        "fload_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_dload_w() -> Result<()> {
    let instruction = Instruction::Dload_w(42);
    let wide_code = 196;
    let code = 24;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("dload_w 42", instruction.to_string());
    assert_eq!(
        "dload_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_aload_w() -> Result<()> {
    let instruction = Instruction::Aload_w(42);
    let wide_code = 196;
    let code = 25;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("aload_w 42", instruction.to_string());
    assert_eq!(
        "aload_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_istore_w() -> Result<()> {
    let instruction = Instruction::Istore_w(42);
    let wide_code = 196;
    let code = 54;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("istore_w 42", instruction.to_string());
    assert_eq!(
        "istore_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_lstore_w() -> Result<()> {
    let instruction = Instruction::Lstore_w(42);
    let wide_code = 196;
    let code = 55;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("lstore_w 42", instruction.to_string());
    assert_eq!(
        "lstore_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_fstore_w() -> Result<()> {
    let instruction = Instruction::Fstore_w(42);
    let wide_code = 196;
    let code = 56;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("fstore_w 42", instruction.to_string());
    assert_eq!(
        "fstore_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_dstore_w() -> Result<()> {
    let instruction = Instruction::Dstore_w(42);
    let wide_code = 196;
    let code = 57;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("dstore_w 42", instruction.to_string());
    assert_eq!(
        "dstore_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_astore_w() -> Result<()> {
    let instruction = Instruction::Astore_w(42);
    let wide_code = 196;
    let code = 58;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("astore_w 42", instruction.to_string());
    assert_eq!(
        "astore_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_iinc_w() -> Result<()> {
    let instruction = Instruction::Iinc_w(42, 3);
    let wide_code = 196;
    let code = 132;
    let expected_bytes = [wide_code, code, 0, 42, 0, 3];

    assert_eq!("iinc_w 42, 3", instruction.to_string());
    assert_eq!(
        "iinc_w 42, 3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_ret_w() -> Result<()> {
    let instruction = Instruction::Ret_w(42);
    let wide_code = 196;
    let code = 169;
    let expected_bytes = [wide_code, code, 0, 42];

    assert_eq!("ret_w 42", instruction.to_string());
    assert_eq!(
        "ret_w 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, wide_code)
}

#[test]
fn test_wide_error() {
    let bytes: [u8; 4] = [196, 0, 1, 2];
    assert_eq!(
        Instruction::from_bytes(&mut ByteReader::new(&bytes)),
        Err(InvalidWideInstruction(0))
    );
}

#[test]
fn standalone_wide_cannot_be_serialized() {
    let mut bytes = Cursor::new(vec![42]);
    assert_eq!(
        Instruction::Wide.to_bytes(&mut bytes),
        Err(InvalidInstruction(Instruction::Wide.code()))
    );
    assert_eq!(bytes.into_inner(), vec![42]);
}
