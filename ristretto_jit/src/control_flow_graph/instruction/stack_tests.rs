use super::*;
use cranelift::prelude::types;
use ristretto_classfile::JavaString;

#[test]
fn test_ldc_integer() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_integer(42)?;
    ldc(&mut stack, &constant_pool, index)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_ldc_float() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_float(42.0)?;
    ldc(&mut stack, &constant_pool, index)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_ldc_string() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_string("foo")?;
    ldc(&mut stack, &constant_pool, index)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_ldc_class() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_class("Foo")?;
    ldc(&mut stack, &constant_pool, index)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_ldc_long_error() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_long(42)?;
    assert!(ldc(&mut stack, &constant_pool, index).is_err());
    Ok(())
}

#[test]
fn test_is_category_1() {
    assert!(is_category_1(types::I32));
    assert!(is_category_1(types::F32));
    assert!(!is_category_1(types::I64));
    assert!(!is_category_1(types::F64));
}

#[test]
fn test_is_category_2() {
    assert!(is_category_2(types::I64));
    assert!(is_category_2(types::F64));
    assert!(!is_category_2(types::I32));
    assert!(!is_category_2(types::F32));
}

#[test]
fn test_push_field_type_int() -> Result<()> {
    let field_types = vec![
        FieldType::Base(BaseType::Boolean),
        FieldType::Base(BaseType::Byte),
        FieldType::Base(BaseType::Char),
        FieldType::Base(BaseType::Int),
        FieldType::Base(BaseType::Short),
    ];
    for field_type in field_types {
        let mut stack = TypeStack::new();
        push_field_type(&mut stack, &field_type)?;
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_push_field_type_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let field_type = FieldType::Base(BaseType::Long);
    push_field_type(&mut stack, &field_type)?;
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_push_field_type_float() -> Result<()> {
    let mut stack = TypeStack::new();
    let field_type = FieldType::Base(BaseType::Float);
    push_field_type(&mut stack, &field_type)?;
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_push_field_type_double() -> Result<()> {
    let mut stack = TypeStack::new();
    let field_type = FieldType::Base(BaseType::Double);
    push_field_type(&mut stack, &field_type)?;
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_push_field_type_object() -> Result<()> {
    let field_types = vec![
        FieldType::Object(JavaString::from("java/lang/String")),
        FieldType::Array(Box::new(FieldType::Base(BaseType::Int))),
    ];
    for field_type in field_types {
        let mut stack = TypeStack::new();
        push_field_type(&mut stack, &field_type)?;
        assert!(stack.pop_object().is_ok());
    }
    Ok(())
}

#[test]
fn test_pop_field_type_int() -> Result<()> {
    let field_types = vec![
        FieldType::Base(BaseType::Boolean),
        FieldType::Base(BaseType::Byte),
        FieldType::Base(BaseType::Char),
        FieldType::Base(BaseType::Int),
        FieldType::Base(BaseType::Short),
    ];
    for field_type in field_types {
        let mut stack = TypeStack::new();
        stack.push_int()?;
        let value_type = pop_field_type(&mut stack, &field_type)?;
        assert_eq!(value_type, types::I32);
    }
    Ok(())
}

#[test]
fn test_pop_field_type_long() -> Result<()> {
    let mut stack = TypeStack::new();
    stack.push_long()?;
    let field_type = FieldType::Base(BaseType::Long);
    let value_type = pop_field_type(&mut stack, &field_type)?;
    assert_eq!(value_type, types::I64);
    Ok(())
}

#[test]
fn test_pop_field_type_float() -> Result<()> {
    let mut stack = TypeStack::new();
    stack.push_float()?;
    let field_type = FieldType::Base(BaseType::Float);
    let value_type = pop_field_type(&mut stack, &field_type)?;
    assert_eq!(value_type, types::F32);
    Ok(())
}

#[test]
fn test_pop_field_type_double() -> Result<()> {
    let mut stack = TypeStack::new();
    stack.push_double()?;
    let field_type = FieldType::Base(BaseType::Double);
    let value_type = pop_field_type(&mut stack, &field_type)?;
    assert_eq!(value_type, types::F64);
    Ok(())
}

#[test]
fn test_pop_field_type_object() -> Result<()> {
    let field_types = vec![
        FieldType::Object(JavaString::from("java/lang/String")),
        FieldType::Array(Box::new(FieldType::Base(BaseType::Int))),
    ];
    for field_type in field_types {
        let mut stack = TypeStack::new();
        stack.push_object()?;
        let value_type = pop_field_type(&mut stack, &field_type)?;
        assert_eq!(value_type, types::I64);
    }
    Ok(())
}

#[test]
fn test_simulate_nop_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Nop,
        Instruction::Iinc(1, 2),
        Instruction::Iinc_w(1, 2),
        Instruction::Goto(1),
        Instruction::Goto_w(1),
        Instruction::Ret(1),
        Instruction::Ret_w(1),
        Instruction::Return,
        Instruction::Wide,
        Instruction::Breakpoint,
        Instruction::Impdep1,
        Instruction::Impdep2,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_aconst_null() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    let instruction = Instruction::Aconst_null;
    simulate(&mut stack, &constant_pool, &instruction)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_iconst_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Iconst_m1,
        Instruction::Iconst_0,
        Instruction::Iconst_1,
        Instruction::Iconst_2,
        Instruction::Iconst_3,
        Instruction::Iconst_4,
        Instruction::Iconst_5,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_lconst_instructions() -> Result<()> {
    let instructions = vec![Instruction::Lconst_0, Instruction::Lconst_1];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_long().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_fconst_instructions() -> Result<()> {
    let instructions = vec![Instruction::Fconst_0, Instruction::Fconst_1];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_float().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_dconst_instructions() -> Result<()> {
    let instructions = vec![Instruction::Dconst_0, Instruction::Dconst_1];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_double().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_bipush_and_sipush_instructions() -> Result<()> {
    let instructions = vec![Instruction::Bipush(1), Instruction::Sipush(1)];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_ldc_instruction() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_integer(42)?;
    let index = u8::try_from(index)?;
    let instruction = Instruction::Ldc(index);
    simulate(&mut stack, &constant_pool, &instruction)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_ldc_w_instruction() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_integer(42)?;
    let instruction = Instruction::Ldc_w(index);
    simulate(&mut stack, &constant_pool, &instruction)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_ldc_w_long_instruction() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_long(42)?;
    let instruction = Instruction::Ldc2_w(index);
    simulate(&mut stack, &constant_pool, &instruction)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_ldc_w_double_instruction() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_double(42.0)?;
    let instruction = Instruction::Ldc2_w(index);
    simulate(&mut stack, &constant_pool, &instruction)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_simulate_ldc_w_int_instruction_error() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let index = constant_pool.add_integer(42)?;
    let instruction = Instruction::Ldc2_w(index);
    let result = simulate(&mut stack, &constant_pool, &instruction);
    assert!(result.is_err());
    Ok(())
}

#[test]
fn test_simulate_iload_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Iload(0),
        Instruction::Iload_w(0),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::Iload_2,
        Instruction::Iload_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_lload_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Lload(0),
        Instruction::Lload_w(0),
        Instruction::Lload_0,
        Instruction::Lload_1,
        Instruction::Lload_2,
        Instruction::Lload_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_long().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_fload_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Fload(0),
        Instruction::Fload_w(0),
        Instruction::Fload_0,
        Instruction::Fload_1,
        Instruction::Fload_2,
        Instruction::Fload_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_float().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_dload_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Dload(0),
        Instruction::Dload_w(0),
        Instruction::Dload_0,
        Instruction::Dload_1,
        Instruction::Dload_2,
        Instruction::Dload_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_double().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_aload_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Aload(0),
        Instruction::Aload_w(0),
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Aload_2,
        Instruction::Aload_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_object().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_iaload() -> Result<()> {
    let instructions = vec![
        Instruction::Iaload,
        Instruction::Baload,
        Instruction::Caload,
        Instruction::Saload,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_object()?;
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_laload() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Laload)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_faload() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Faload)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_daload() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Daload)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_simulate_aaload() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Aaload)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_istore_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Istore(0),
        Instruction::Istore_w(0),
        Instruction::Istore_0,
        Instruction::Istore_1,
        Instruction::Istore_2,
        Instruction::Istore_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_lstore_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Lstore(0),
        Instruction::Lstore_w(0),
        Instruction::Lstore_0,
        Instruction::Lstore_1,
        Instruction::Lstore_2,
        Instruction::Lstore_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_long()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_fstore_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Fstore(0),
        Instruction::Fstore_w(0),
        Instruction::Fstore_0,
        Instruction::Fstore_1,
        Instruction::Fstore_2,
        Instruction::Fstore_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_float()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_dstore_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Dstore(0),
        Instruction::Dstore_w(0),
        Instruction::Dstore_0,
        Instruction::Dstore_1,
        Instruction::Dstore_2,
        Instruction::Dstore_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_double()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_astore_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Astore(0),
        Instruction::Astore_w(0),
        Instruction::Astore_0,
        Instruction::Astore_1,
        Instruction::Astore_2,
        Instruction::Astore_3,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_object()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_iastore_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Iastore,
        Instruction::Bastore,
        Instruction::Castore,
        Instruction::Sastore,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_object()?;
        stack.push_int()?;
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_lastore() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Lastore)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_fastore() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::Fastore)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_dastore() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    stack.push_double()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dastore)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_aastore() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    stack.push_int()?;
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Aastore)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_pop() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Pop)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_pop2_int() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Pop2)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_pop2_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Pop2)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_dup() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup)?;
    assert_eq!(stack.len(), 2);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup_x1() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup_x1)?;
    assert_eq!(stack.len(), 3);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup_x2_int() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    stack.push_int()?;
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup_x2)?;
    assert_eq!(stack.len(), 4);
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup_x2_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup_x2)?;
    assert_eq!(stack.len(), 3);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_int() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2)?;
    assert_eq!(stack.len(), 4);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2)?;
    assert_eq!(stack.len(), 2);
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_x1_int() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    stack.push_float()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2_x1)?;
    assert_eq!(stack.len(), 5);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_x1_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2_x1)?;
    assert_eq!(stack.len(), 3);
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_x2_int_int() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    stack.push_int()?;
    stack.push_float()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2_x2)?;
    assert_eq!(stack.len(), 6);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_x2_int_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    stack.push_float()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2_x2)?;
    assert_eq!(stack.len(), 5);
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_x2_long_int() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    stack.push_int()?;
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2_x2)?;
    assert_eq!(stack.len(), 4);
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_int().is_ok());
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dup2_x2_long_long() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dup2_x2)?;
    assert_eq!(stack.len(), 3);
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_long().is_ok());
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_swap() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Swap)?;
    assert_eq!(stack.len(), 2);
    assert!(stack.pop_float().is_ok());
    assert!(stack.pop_int().is_ok());
    Ok(())
}
