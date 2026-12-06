use super::test_instruction;
use crate::ConstantPool;
use crate::attributes::Instruction;
use crate::error::Result;

#[test]
fn test_nop() -> Result<()> {
    let instruction = Instruction::Nop;
    let code = 0;
    let expected_bytes = [code];

    assert_eq!("nop", instruction.to_string());
    assert_eq!(
        "nop",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aconst_null() -> Result<()> {
    let instruction = Instruction::Aconst_null;
    let code = 1;
    let expected_bytes = [code];

    assert_eq!("aconst_null", instruction.to_string());
    assert_eq!(
        "aconst_null",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_m1() -> Result<()> {
    let instruction = Instruction::Iconst_m1;
    let code = 2;
    let expected_bytes = [code];

    assert_eq!("iconst_m1", instruction.to_string());
    assert_eq!(
        "iconst_m1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_0() -> Result<()> {
    let instruction = Instruction::Iconst_0;
    let code = 3;
    let expected_bytes = [code];

    assert_eq!("iconst_0", instruction.to_string());
    assert_eq!(
        "iconst_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_1() -> Result<()> {
    let instruction = Instruction::Iconst_1;
    let code = 4;
    let expected_bytes = [code];

    assert_eq!("iconst_1", instruction.to_string());
    assert_eq!(
        "iconst_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_2() -> Result<()> {
    let instruction = Instruction::Iconst_2;
    let code = 5;
    let expected_bytes = [code];

    assert_eq!("iconst_2", instruction.to_string());
    assert_eq!(
        "iconst_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_3() -> Result<()> {
    let instruction = Instruction::Iconst_3;
    let code = 6;
    let expected_bytes = [code];

    assert_eq!("iconst_3", instruction.to_string());
    assert_eq!(
        "iconst_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_4() -> Result<()> {
    let instruction = Instruction::Iconst_4;
    let code = 7;
    let expected_bytes = [code];

    assert_eq!("iconst_4", instruction.to_string());
    assert_eq!(
        "iconst_4",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iconst_5() -> Result<()> {
    let instruction = Instruction::Iconst_5;
    let code = 8;
    let expected_bytes = [code];

    assert_eq!("iconst_5", instruction.to_string());
    assert_eq!(
        "iconst_5",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lconst_0() -> Result<()> {
    let instruction = Instruction::Lconst_0;
    let code = 9;
    let expected_bytes = [code];

    assert_eq!("lconst_0", instruction.to_string());
    assert_eq!(
        "lconst_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lconst_1() -> Result<()> {
    let instruction = Instruction::Lconst_1;
    let code = 10;
    let expected_bytes = [code];

    assert_eq!("lconst_1", instruction.to_string());
    assert_eq!(
        "lconst_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fconst_0() -> Result<()> {
    let instruction = Instruction::Fconst_0;
    let code = 11;
    let expected_bytes = [code];

    assert_eq!("fconst_0", instruction.to_string());
    assert_eq!(
        "fconst_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fconst_1() -> Result<()> {
    let instruction = Instruction::Fconst_1;
    let code = 12;
    let expected_bytes = [code];

    assert_eq!("fconst_1", instruction.to_string());
    assert_eq!(
        "fconst_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fconst_2() -> Result<()> {
    let instruction = Instruction::Fconst_2;
    let code = 13;
    let expected_bytes = [code];

    assert_eq!("fconst_2", instruction.to_string());
    assert_eq!(
        "fconst_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dconst_0() -> Result<()> {
    let instruction = Instruction::Dconst_0;
    let code = 14;
    let expected_bytes = [code];

    assert_eq!("dconst_0", instruction.to_string());
    assert_eq!(
        "dconst_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dconst_1() -> Result<()> {
    let instruction = Instruction::Dconst_1;
    let code = 15;
    let expected_bytes = [code];

    assert_eq!("dconst_1", instruction.to_string());
    assert_eq!(
        "dconst_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_bipush() -> Result<()> {
    let instruction = Instruction::Bipush(42);
    let code = 16;
    let expected_bytes = [code, 42];

    assert_eq!("bipush 42", instruction.to_string());
    assert_eq!(
        "bipush 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_sipush() -> Result<()> {
    let instruction = Instruction::Sipush(42);
    let code = 17;
    let expected_bytes = [code, 0, 42];

    assert_eq!("sipush 42", instruction.to_string());
    assert_eq!(
        "sipush 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ldc() -> Result<()> {
    let instruction = Instruction::Ldc(42);
    let code = 18;
    let expected_bytes = [code, 42];

    assert_eq!("ldc #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_string("foo")?;
    assert_eq!(
        "ldc #2 // String foo",
        Instruction::Ldc(u8::try_from(index)?).to_formatted_string(&constant_pool)?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ldc_w() -> Result<()> {
    let instruction = Instruction::Ldc_w(42);
    let code = 19;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ldc_w #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_string("foo")?;
    assert_eq!(
        "ldc_w #2 // String foo",
        Instruction::Ldc_w(index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ldc2_w() -> Result<()> {
    let instruction = Instruction::Ldc2_w(42);
    let code = 20;
    let expected_bytes = [code, 0, 42];

    assert_eq!("ldc2_w #42", instruction.to_string());
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_string("foo")?;
    assert_eq!(
        "ldc2_w #2 // String foo",
        Instruction::Ldc2_w(index).to_formatted_string(&constant_pool)?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iload() -> Result<()> {
    let instruction = Instruction::Iload(42);
    let code = 21;
    let expected_bytes = [code, 42];

    assert_eq!("iload 42", instruction.to_string());
    assert_eq!(
        "iload 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lload() -> Result<()> {
    let instruction = Instruction::Lload(42);
    let code = 22;
    let expected_bytes = [code, 42];

    assert_eq!("lload 42", instruction.to_string());
    assert_eq!(
        "lload 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fload() -> Result<()> {
    let instruction = Instruction::Fload(42);
    let code = 23;
    let expected_bytes = [code, 42];

    assert_eq!("fload 42", instruction.to_string());
    assert_eq!(
        "fload 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dload() -> Result<()> {
    let instruction = Instruction::Dload(42);
    let code = 24;
    let expected_bytes = [code, 42];

    assert_eq!("dload 42", instruction.to_string());
    assert_eq!(
        "dload 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(43), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aload() -> Result<()> {
    let instruction = Instruction::Aload(42);
    let code = 25;
    let expected_bytes = [code, 42];

    assert_eq!("aload 42", instruction.to_string());
    assert_eq!(
        "aload 42",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iload_0() -> Result<()> {
    let instruction = Instruction::Iload_0;
    let code = 26;
    let expected_bytes = [code];

    assert_eq!("iload_0", instruction.to_string());
    assert_eq!(
        "iload_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(0), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iload_1() -> Result<()> {
    let instruction = Instruction::Iload_1;
    let code = 27;
    let expected_bytes = [code];

    assert_eq!("iload_1", instruction.to_string());
    assert_eq!(
        "iload_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iload_2() -> Result<()> {
    let instruction = Instruction::Iload_2;
    let code = 28;
    let expected_bytes = [code];

    assert_eq!("iload_2", instruction.to_string());
    assert_eq!(
        "iload_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iload_3() -> Result<()> {
    let instruction = Instruction::Iload_3;
    let code = 29;
    let expected_bytes = [code];

    assert_eq!("iload_3", instruction.to_string());
    assert_eq!(
        "iload_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lload_0() -> Result<()> {
    let instruction = Instruction::Lload_0;
    let code = 30;
    let expected_bytes = [code];

    assert_eq!("lload_0", instruction.to_string());
    assert_eq!(
        "lload_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lload_1() -> Result<()> {
    let instruction = Instruction::Lload_1;
    let code = 31;
    let expected_bytes = [code];

    assert_eq!("lload_1", instruction.to_string());
    assert_eq!(
        "lload_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lload_2() -> Result<()> {
    let instruction = Instruction::Lload_2;
    let code = 32;
    let expected_bytes = [code];

    assert_eq!("lload_2", instruction.to_string());
    assert_eq!(
        "lload_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lload_3() -> Result<()> {
    let instruction = Instruction::Lload_3;
    let code = 33;
    let expected_bytes = [code];

    assert_eq!("lload_3", instruction.to_string());
    assert_eq!(
        "lload_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(4), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fload_0() -> Result<()> {
    let instruction = Instruction::Fload_0;
    let code = 34;
    let expected_bytes = [code];

    assert_eq!("fload_0", instruction.to_string());
    assert_eq!(
        "fload_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(0), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fload_1() -> Result<()> {
    let instruction = Instruction::Fload_1;
    let code = 35;
    let expected_bytes = [code];

    assert_eq!("fload_1", instruction.to_string());
    assert_eq!(
        "fload_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fload_2() -> Result<()> {
    let instruction = Instruction::Fload_2;
    let code = 36;
    let expected_bytes = [code];

    assert_eq!("fload_2", instruction.to_string());
    assert_eq!(
        "fload_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fload_3() -> Result<()> {
    let instruction = Instruction::Fload_3;
    let code = 37;
    let expected_bytes = [code];

    assert_eq!("fload_3", instruction.to_string());
    assert_eq!(
        "fload_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dload_0() -> Result<()> {
    let instruction = Instruction::Dload_0;
    let code = 38;
    let expected_bytes = [code];

    assert_eq!("dload_0", instruction.to_string());
    assert_eq!(
        "dload_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dload_1() -> Result<()> {
    let instruction = Instruction::Dload_1;
    let code = 39;
    let expected_bytes = [code];

    assert_eq!("dload_1", instruction.to_string());
    assert_eq!(
        "dload_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dload_2() -> Result<()> {
    let instruction = Instruction::Dload_2;
    let code = 40;
    let expected_bytes = [code];

    assert_eq!("dload_2", instruction.to_string());
    assert_eq!(
        "dload_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dload_3() -> Result<()> {
    let instruction = Instruction::Dload_3;
    let code = 41;
    let expected_bytes = [code];

    assert_eq!("dload_3", instruction.to_string());
    assert_eq!(
        "dload_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(4), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aload_0() -> Result<()> {
    let instruction = Instruction::Aload_0;
    let code = 42;
    let expected_bytes = [code];

    assert_eq!("aload_0", instruction.to_string());
    assert_eq!(
        "aload_0",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(0), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aload_1() -> Result<()> {
    let instruction = Instruction::Aload_1;
    let code = 43;
    let expected_bytes = [code];

    assert_eq!("aload_1", instruction.to_string());
    assert_eq!(
        "aload_1",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(1), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aload_2() -> Result<()> {
    let instruction = Instruction::Aload_2;
    let code = 44;
    let expected_bytes = [code];

    assert_eq!("aload_2", instruction.to_string());
    assert_eq!(
        "aload_2",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(2), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aload_3() -> Result<()> {
    let instruction = Instruction::Aload_3;
    let code = 45;
    let expected_bytes = [code];

    assert_eq!("aload_3", instruction.to_string());
    assert_eq!(
        "aload_3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(3), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iaload() -> Result<()> {
    let instruction = Instruction::Iaload;
    let code = 46;
    let expected_bytes = [code];

    assert_eq!("iaload", instruction.to_string());
    assert_eq!(
        "iaload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_laload() -> Result<()> {
    let instruction = Instruction::Laload;
    let code = 47;
    let expected_bytes = [code];

    assert_eq!("laload", instruction.to_string());
    assert_eq!(
        "laload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_faload() -> Result<()> {
    let instruction = Instruction::Faload;
    let code = 48;
    let expected_bytes = [code];

    assert_eq!("faload", instruction.to_string());
    assert_eq!(
        "faload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_daload() -> Result<()> {
    let instruction = Instruction::Daload;
    let code = 49;
    let expected_bytes = [code];

    assert_eq!("daload", instruction.to_string());
    assert_eq!(
        "daload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_aaload() -> Result<()> {
    let instruction = Instruction::Aaload;
    let code = 50;
    let expected_bytes = [code];

    assert_eq!("aaload", instruction.to_string());
    assert_eq!(
        "aaload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_baload() -> Result<()> {
    let instruction = Instruction::Baload;
    let code = 51;
    let expected_bytes = [code];

    assert_eq!("baload", instruction.to_string());
    assert_eq!(
        "baload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_caload() -> Result<()> {
    let instruction = Instruction::Caload;
    let code = 52;
    let expected_bytes = [code];

    assert_eq!("caload", instruction.to_string());
    assert_eq!(
        "caload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_saload() -> Result<()> {
    let instruction = Instruction::Saload;
    let code = 53;
    let expected_bytes = [code];

    assert_eq!("saload", instruction.to_string());
    assert_eq!(
        "saload",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}
