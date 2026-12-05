use super::test_instruction;
use crate::ConstantPool;
use crate::attributes::Instruction;
use crate::error::Result;

#[test]
fn test_istore() -> Result<()> {
    let instruction = Instruction::Istore(42);
    let code = 54;
    let expected_bytes = [code, 42];

    assert_eq!("istore 42", instruction.to_string());
    assert_eq!(
        "istore 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lstore() -> Result<()> {
    let instruction = Instruction::Lstore(42);
    let code = 55;
    let expected_bytes = [code, 42];

    assert_eq!("lstore 42", instruction.to_string());
    assert_eq!(
        "lstore 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fstore() -> Result<()> {
    let instruction = Instruction::Fstore(42);
    let code = 56;
    let expected_bytes = [code, 42];

    assert_eq!("fstore 42", instruction.to_string());
    assert_eq!(
        "fstore 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dstore() -> Result<()> {
    let instruction = Instruction::Dstore(42);
    let code = 57;
    let expected_bytes = [code, 42];

    assert_eq!("dstore 42", instruction.to_string());
    assert_eq!(
        "dstore 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_astore() -> Result<()> {
    let instruction = Instruction::Astore(42);
    let code = 58;
    let expected_bytes = [code, 42];

    assert_eq!("astore 42", instruction.to_string());
    assert_eq!(
        "astore 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_istore_0() -> Result<()> {
    let instruction = Instruction::Istore_0;
    let code = 59;
    let expected_bytes = [code];

    assert_eq!("istore_0", instruction.to_string());
    assert_eq!(
        "istore_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(0), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_istore_1() -> Result<()> {
    let instruction = Instruction::Istore_1;
    let code = 60;
    let expected_bytes = [code];

    assert_eq!("istore_1", instruction.to_string());
    assert_eq!(
        "istore_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_istore_2() -> Result<()> {
    let instruction = Instruction::Istore_2;
    let code = 61;
    let expected_bytes = [code];

    assert_eq!("istore_2", instruction.to_string());
    assert_eq!(
        "istore_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_istore_3() -> Result<()> {
    let instruction = Instruction::Istore_3;
    let code = 62;
    let expected_bytes = [code];

    assert_eq!("istore_3", instruction.to_string());
    assert_eq!(
        "istore_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lstore_0() -> Result<()> {
    let instruction = Instruction::Lstore_0;
    let code = 63;
    let expected_bytes = [code];

    assert_eq!("lstore_0", instruction.to_string());
    assert_eq!(
        "lstore_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lstore_1() -> Result<()> {
    let instruction = Instruction::Lstore_1;
    let code = 64;
    let expected_bytes = [code];

    assert_eq!("lstore_1", instruction.to_string());
    assert_eq!(
        "lstore_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lstore_2() -> Result<()> {
    let instruction = Instruction::Lstore_2;
    let code = 65;
    let expected_bytes = [code];

    assert_eq!("lstore_2", instruction.to_string());
    assert_eq!(
        "lstore_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lstore_3() -> Result<()> {
    let instruction = Instruction::Lstore_3;
    let code = 66;
    let expected_bytes = [code];

    assert_eq!("lstore_3", instruction.to_string());
    assert_eq!(
        "lstore_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(4), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fstore_0() -> Result<()> {
    let instruction = Instruction::Fstore_0;
    let code = 67;
    let expected_bytes = [code];

    assert_eq!("fstore_0", instruction.to_string());
    assert_eq!(
        "fstore_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(0), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fstore_1() -> Result<()> {
    let instruction = Instruction::Fstore_1;
    let code = 68;
    let expected_bytes = [code];

    assert_eq!("fstore_1", instruction.to_string());
    assert_eq!(
        "fstore_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fstore_2() -> Result<()> {
    let instruction = Instruction::Fstore_2;
    let code = 69;
    let expected_bytes = [code];

    assert_eq!("fstore_2", instruction.to_string());
    assert_eq!(
        "fstore_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fstore_3() -> Result<()> {
    let instruction = Instruction::Fstore_3;
    let code = 70;
    let expected_bytes = [code];

    assert_eq!("fstore_3", instruction.to_string());
    assert_eq!(
        "fstore_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dstore_0() -> Result<()> {
    let instruction = Instruction::Dstore_0;
    let code = 71;
    let expected_bytes = [code];

    assert_eq!("dstore_0", instruction.to_string());
    assert_eq!(
        "dstore_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dstore_1() -> Result<()> {
    let instruction = Instruction::Dstore_1;
    let code = 72;
    let expected_bytes = [code];

    assert_eq!("dstore_1", instruction.to_string());
    assert_eq!(
        "dstore_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dstore_2() -> Result<()> {
    let instruction = Instruction::Dstore_2;
    let code = 73;
    let expected_bytes = [code];

    assert_eq!("dstore_2", instruction.to_string());
    assert_eq!(
        "dstore_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dstore_3() -> Result<()> {
    let instruction = Instruction::Dstore_3;
    let code = 74;
    let expected_bytes = [code];

    assert_eq!("dstore_3", instruction.to_string());
    assert_eq!(
        "dstore_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(4), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_astore_0() -> Result<()> {
    let instruction = Instruction::Astore_0;
    let code = 75;
    let expected_bytes = [code];

    assert_eq!("astore_0", instruction.to_string());
    assert_eq!(
        "astore_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(0), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_astore_1() -> Result<()> {
    let instruction = Instruction::Astore_1;
    let code = 76;
    let expected_bytes = [code];

    assert_eq!("astore_1", instruction.to_string());
    assert_eq!(
        "astore_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_astore_2() -> Result<()> {
    let instruction = Instruction::Astore_2;
    let code = 77;
    let expected_bytes = [code];

    assert_eq!("astore_2", instruction.to_string());
    assert_eq!(
        "astore_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_astore_3() -> Result<()> {
    let instruction = Instruction::Astore_3;
    let code = 78;
    let expected_bytes = [code];

    assert_eq!("astore_3", instruction.to_string());
    assert_eq!(
        "astore_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iastore() -> Result<()> {
    let instruction = Instruction::Iastore;
    let code = 79;
    let expected_bytes = [code];

    assert_eq!("iastore", instruction.to_string());
    assert_eq!(
        "iastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lastore() -> Result<()> {
    let instruction = Instruction::Lastore;
    let code = 80;
    let expected_bytes = [code];

    assert_eq!("lastore", instruction.to_string());
    assert_eq!(
        "lastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-4, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fastore() -> Result<()> {
    let instruction = Instruction::Fastore;
    let code = 81;
    let expected_bytes = [code];

    assert_eq!("fastore", instruction.to_string());
    assert_eq!(
        "fastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dastore() -> Result<()> {
    let instruction = Instruction::Dastore;
    let code = 82;
    let expected_bytes = [code];

    assert_eq!("dastore", instruction.to_string());
    assert_eq!(
        "dastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-4, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aastore() -> Result<()> {
    let instruction = Instruction::Aastore;
    let code = 83;
    let expected_bytes = [code];

    assert_eq!("aastore", instruction.to_string());
    assert_eq!(
        "aastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_bastore() -> Result<()> {
    let instruction = Instruction::Bastore;
    let code = 84;
    let expected_bytes = [code];

    assert_eq!("bastore", instruction.to_string());
    assert_eq!(
        "bastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_castore() -> Result<()> {
    let instruction = Instruction::Castore;
    let code = 85;
    let expected_bytes = [code];

    assert_eq!("castore", instruction.to_string());
    assert_eq!(
        "castore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_sastore() -> Result<()> {
    let instruction = Instruction::Sastore;
    let code = 86;
    let expected_bytes = [code];

    assert_eq!("sastore", instruction.to_string());
    assert_eq!(
        "sastore",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_pop() -> Result<()> {
    let instruction = Instruction::Pop;
    let code = 87;
    let expected_bytes = [code];

    assert_eq!("pop", instruction.to_string());
    assert_eq!(
        "pop",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_pop2() -> Result<()> {
    let instruction = Instruction::Pop2;
    let code = 88;
    let expected_bytes = [code];

    assert_eq!("pop2", instruction.to_string());
    assert_eq!(
        "pop2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dup() -> Result<()> {
    let instruction = Instruction::Dup;
    let code = 89;
    let expected_bytes = [code];

    assert_eq!("dup", instruction.to_string());
    assert_eq!(
        "dup",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dup_x1() -> Result<()> {
    let instruction = Instruction::Dup_x1;
    let code = 90;
    let expected_bytes = [code];

    assert_eq!("dup_x1", instruction.to_string());
    assert_eq!(
        "dup_x1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dup_x2() -> Result<()> {
    let instruction = Instruction::Dup_x2;
    let code = 91;
    let expected_bytes = [code];

    assert_eq!("dup_x2", instruction.to_string());
    assert_eq!(
        "dup_x2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dup2() -> Result<()> {
    let instruction = Instruction::Dup2;
    let code = 92;
    let expected_bytes = [code];

    assert_eq!("dup2", instruction.to_string());
    assert_eq!(
        "dup2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dup2_x1() -> Result<()> {
    let instruction = Instruction::Dup2_x1;
    let code = 93;
    let expected_bytes = [code];

    assert_eq!("dup2_x1", instruction.to_string());
    assert_eq!(
        "dup2_x1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dup2_x2() -> Result<()> {
    let instruction = Instruction::Dup2_x2;
    let code = 94;
    let expected_bytes = [code];

    assert_eq!("dup2_x2", instruction.to_string());
    assert_eq!(
        "dup2_x2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_swap() -> Result<()> {
    let instruction = Instruction::Swap;
    let code = 95;
    let expected_bytes = [code];

    assert_eq!("swap", instruction.to_string());
    assert_eq!(
        "swap",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}
