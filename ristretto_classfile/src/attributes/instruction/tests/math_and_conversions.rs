use super::test_instruction;
use crate::ConstantPool;
use crate::attributes::Instruction;
use crate::error::Result;

#[test]
fn test_iadd() -> Result<()> {
    let instruction = Instruction::Iadd;
    let code = 96;
    let expected_bytes = [code];

    assert_eq!("iadd", instruction.to_string());
    assert_eq!(
        "iadd",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ladd() -> Result<()> {
    let instruction = Instruction::Ladd;
    let code = 97;
    let expected_bytes = [code];

    assert_eq!("ladd", instruction.to_string());
    assert_eq!(
        "ladd",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fadd() -> Result<()> {
    let instruction = Instruction::Fadd;
    let code = 98;
    let expected_bytes = [code];

    assert_eq!("fadd", instruction.to_string());
    assert_eq!(
        "fadd",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dadd() -> Result<()> {
    let instruction = Instruction::Dadd;
    let code = 99;
    let expected_bytes = [code];

    assert_eq!("dadd", instruction.to_string());
    assert_eq!(
        "dadd",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_isub() -> Result<()> {
    let instruction = Instruction::Isub;
    let code = 100;
    let expected_bytes = [code];

    assert_eq!("isub", instruction.to_string());
    assert_eq!(
        "isub",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lsub() -> Result<()> {
    let instruction = Instruction::Lsub;
    let code = 101;
    let expected_bytes = [code];

    assert_eq!("lsub", instruction.to_string());
    assert_eq!(
        "lsub",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fsub() -> Result<()> {
    let instruction = Instruction::Fsub;
    let code = 102;
    let expected_bytes = [code];

    assert_eq!("fsub", instruction.to_string());
    assert_eq!(
        "fsub",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dsub() -> Result<()> {
    let instruction = Instruction::Dsub;
    let code = 103;
    let expected_bytes = [code];

    assert_eq!("dsub", instruction.to_string());
    assert_eq!(
        "dsub",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_imul() -> Result<()> {
    let instruction = Instruction::Imul;
    let code = 104;
    let expected_bytes = [code];

    assert_eq!("imul", instruction.to_string());
    assert_eq!(
        "imul",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lmul() -> Result<()> {
    let instruction = Instruction::Lmul;
    let code = 105;
    let expected_bytes = [code];

    assert_eq!("lmul", instruction.to_string());
    assert_eq!(
        "lmul",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fmul() -> Result<()> {
    let instruction = Instruction::Fmul;
    let code = 106;
    let expected_bytes = [code];

    assert_eq!("fmul", instruction.to_string());
    assert_eq!(
        "fmul",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dmul() -> Result<()> {
    let instruction = Instruction::Dmul;
    let code = 107;
    let expected_bytes = [code];

    assert_eq!("dmul", instruction.to_string());
    assert_eq!(
        "dmul",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_idiv() -> Result<()> {
    let instruction = Instruction::Idiv;
    let code = 108;
    let expected_bytes = [code];

    assert_eq!("idiv", instruction.to_string());
    assert_eq!(
        "idiv",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ldiv() -> Result<()> {
    let instruction = Instruction::Ldiv;
    let code = 109;
    let expected_bytes = [code];

    assert_eq!("ldiv", instruction.to_string());
    assert_eq!(
        "ldiv",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fdiv() -> Result<()> {
    let instruction = Instruction::Fdiv;
    let code = 110;
    let expected_bytes = [code];

    assert_eq!("fdiv", instruction.to_string());
    assert_eq!(
        "fdiv",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ddiv() -> Result<()> {
    let instruction = Instruction::Ddiv;
    let code = 111;
    let expected_bytes = [code];

    assert_eq!("ddiv", instruction.to_string());
    assert_eq!(
        "ddiv",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_irem() -> Result<()> {
    let instruction = Instruction::Irem;
    let code = 112;
    let expected_bytes = [code];

    assert_eq!("irem", instruction.to_string());
    assert_eq!(
        "irem",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lrem() -> Result<()> {
    let instruction = Instruction::Lrem;
    let code = 113;
    let expected_bytes = [code];

    assert_eq!("lrem", instruction.to_string());
    assert_eq!(
        "lrem",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_frem() -> Result<()> {
    let instruction = Instruction::Frem;
    let code = 114;
    let expected_bytes = [code];

    assert_eq!("frem", instruction.to_string());
    assert_eq!(
        "frem",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_drem() -> Result<()> {
    let instruction = Instruction::Drem;
    let code = 115;
    let expected_bytes = [code];

    assert_eq!("drem", instruction.to_string());
    assert_eq!(
        "drem",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ineg() -> Result<()> {
    let instruction = Instruction::Ineg;
    let code = 116;
    let expected_bytes = [code];

    assert_eq!("ineg", instruction.to_string());
    assert_eq!(
        "ineg",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lneg() -> Result<()> {
    let instruction = Instruction::Lneg;
    let code = 117;
    let expected_bytes = [code];

    assert_eq!("lneg", instruction.to_string());
    assert_eq!(
        "lneg",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fneg() -> Result<()> {
    let instruction = Instruction::Fneg;
    let code = 118;
    let expected_bytes = [code];

    assert_eq!("fneg", instruction.to_string());
    assert_eq!(
        "fneg",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dneg() -> Result<()> {
    let instruction = Instruction::Dneg;
    let code = 119;
    let expected_bytes = [code];

    assert_eq!("dneg", instruction.to_string());
    assert_eq!(
        "dneg",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ishl() -> Result<()> {
    let instruction = Instruction::Ishl;
    let code = 120;
    let expected_bytes = [code];

    assert_eq!("ishl", instruction.to_string());
    assert_eq!(
        "ishl",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lshl() -> Result<()> {
    let instruction = Instruction::Lshl;
    let code = 121;
    let expected_bytes = [code];

    assert_eq!("lshl", instruction.to_string());
    assert_eq!(
        "lshl",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ishr() -> Result<()> {
    let instruction = Instruction::Ishr;
    let code = 122;
    let expected_bytes = [code];

    assert_eq!("ishr", instruction.to_string());
    assert_eq!(
        "ishr",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lshr() -> Result<()> {
    let instruction = Instruction::Lshr;
    let code = 123;
    let expected_bytes = [code];

    assert_eq!("lshr", instruction.to_string());
    assert_eq!(
        "lshr",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iushr() -> Result<()> {
    let instruction = Instruction::Iushr;
    let code = 124;
    let expected_bytes = [code];

    assert_eq!("iushr", instruction.to_string());
    assert_eq!(
        "iushr",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lushr() -> Result<()> {
    let instruction = Instruction::Lushr;
    let code = 125;
    let expected_bytes = [code];

    assert_eq!("lushr", instruction.to_string());
    assert_eq!(
        "lushr",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iand() -> Result<()> {
    let instruction = Instruction::Iand;
    let code = 126;
    let expected_bytes = [code];

    assert_eq!("iand", instruction.to_string());
    assert_eq!(
        "iand",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_land() -> Result<()> {
    let instruction = Instruction::Land;
    let code = 127;
    let expected_bytes = [code];

    assert_eq!("land", instruction.to_string());
    assert_eq!(
        "land",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ior() -> Result<()> {
    let instruction = Instruction::Ior;
    let code = 128;
    let expected_bytes = [code];

    assert_eq!("ior", instruction.to_string());
    assert_eq!(
        "ior",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lor() -> Result<()> {
    let instruction = Instruction::Lor;
    let code = 129;
    let expected_bytes = [code];

    assert_eq!("lor", instruction.to_string());
    assert_eq!(
        "lor",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_ixor() -> Result<()> {
    let instruction = Instruction::Ixor;
    let code = 130;
    let expected_bytes = [code];

    assert_eq!("ixor", instruction.to_string());
    assert_eq!(
        "ixor",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lxor() -> Result<()> {
    let instruction = Instruction::Lxor;
    let code = 131;
    let expected_bytes = [code];

    assert_eq!("lxor", instruction.to_string());
    assert_eq!(
        "lxor",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-2, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_iinc() -> Result<()> {
    let instruction = Instruction::Iinc(42, 3);
    let code = 132;
    let expected_bytes = [code, 42, 3];

    assert_eq!("iinc 42, 3", instruction.to_string());
    assert_eq!(
        "iinc 42, 3",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(Some(42), instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_i2l() -> Result<()> {
    let instruction = Instruction::I2l;
    let code = 133;
    let expected_bytes = [code];

    assert_eq!("i2l", instruction.to_string());
    assert_eq!(
        "i2l",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_i2f() -> Result<()> {
    let instruction = Instruction::I2f;
    let code = 134;
    let expected_bytes = [code];

    assert_eq!("i2f", instruction.to_string());
    assert_eq!(
        "i2f",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_i2d() -> Result<()> {
    let instruction = Instruction::I2d;
    let code = 135;
    let expected_bytes = [code];

    assert_eq!("i2d", instruction.to_string());
    assert_eq!(
        "i2d",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_l2i() -> Result<()> {
    let instruction = Instruction::L2i;
    let code = 136;
    let expected_bytes = [code];

    assert_eq!("l2i", instruction.to_string());
    assert_eq!(
        "l2i",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_l2f() -> Result<()> {
    let instruction = Instruction::L2f;
    let code = 137;
    let expected_bytes = [code];

    assert_eq!("l2f", instruction.to_string());
    assert_eq!(
        "l2f",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_l2d() -> Result<()> {
    let instruction = Instruction::L2d;
    let code = 138;
    let expected_bytes = [code];

    assert_eq!("l2d", instruction.to_string());
    assert_eq!(
        "l2d",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_f2i() -> Result<()> {
    let instruction = Instruction::F2i;
    let code = 139;
    let expected_bytes = [code];

    assert_eq!("f2i", instruction.to_string());
    assert_eq!(
        "f2i",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_f2l() -> Result<()> {
    let instruction = Instruction::F2l;
    let code = 140;
    let expected_bytes = [code];

    assert_eq!("f2l", instruction.to_string());
    assert_eq!(
        "f2l",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_f2d() -> Result<()> {
    let instruction = Instruction::F2d;
    let code = 141;
    let expected_bytes = [code];

    assert_eq!("f2d", instruction.to_string());
    assert_eq!(
        "f2d",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_d2i() -> Result<()> {
    let instruction = Instruction::D2i;
    let code = 142;
    let expected_bytes = [code];

    assert_eq!("d2i", instruction.to_string());
    assert_eq!(
        "d2i",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_d2l() -> Result<()> {
    let instruction = Instruction::D2l;
    let code = 143;
    let expected_bytes = [code];

    assert_eq!("d2l", instruction.to_string());
    assert_eq!(
        "d2l",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_d2f() -> Result<()> {
    let instruction = Instruction::D2f;
    let code = 144;
    let expected_bytes = [code];

    assert_eq!("d2f", instruction.to_string());
    assert_eq!(
        "d2f",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_i2b() -> Result<()> {
    let instruction = Instruction::I2b;
    let code = 145;
    let expected_bytes = [code];

    assert_eq!("i2b", instruction.to_string());
    assert_eq!(
        "i2b",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_i2c() -> Result<()> {
    let instruction = Instruction::I2c;
    let code = 146;
    let expected_bytes = [code];

    assert_eq!("i2c", instruction.to_string());
    assert_eq!(
        "i2c",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_i2s() -> Result<()> {
    let instruction = Instruction::I2s;
    let code = 147;
    let expected_bytes = [code];

    assert_eq!("i2s", instruction.to_string());
    assert_eq!(
        "i2s",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(0, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_lcmp() -> Result<()> {
    let instruction = Instruction::Lcmp;
    let code = 148;
    let expected_bytes = [code];

    assert_eq!("lcmp", instruction.to_string());
    assert_eq!(
        "lcmp",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fcmpl() -> Result<()> {
    let instruction = Instruction::Fcmpl;
    let code = 149;
    let expected_bytes = [code];

    assert_eq!("fcmpl", instruction.to_string());
    assert_eq!(
        "fcmpl",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_fcmpg() -> Result<()> {
    let instruction = Instruction::Fcmpg;
    let code = 150;
    let expected_bytes = [code];

    assert_eq!("fcmpg", instruction.to_string());
    assert_eq!(
        "fcmpg",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-1, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dcmpl() -> Result<()> {
    let instruction = Instruction::Dcmpl;
    let code = 151;
    let expected_bytes = [code];

    assert_eq!("dcmpl", instruction.to_string());
    assert_eq!(
        "dcmpl",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}

#[test]
fn test_dcmpg() -> Result<()> {
    let instruction = Instruction::Dcmpg;
    let code = 152;
    let expected_bytes = [code];

    assert_eq!("dcmpg", instruction.to_string());
    assert_eq!(
        "dcmpg",
        instruction.to_formatted_string(&ConstantPool::new())?
    );
    assert_eq!(-3, instruction.stack_delta(&ConstantPool::new())?);
    assert_eq!(None, instruction.max_locals_index()?);
    test_instruction(&instruction, &expected_bytes, code)
}
