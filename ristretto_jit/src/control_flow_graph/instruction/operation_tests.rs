use super::*;
use indexmap::IndexMap;
use ristretto_classfile::attributes::{ArrayType, LookupSwitch, TableSwitch};

#[test]
fn test_simulate_imath_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Iadd,
        Instruction::Isub,
        Instruction::Imul,
        Instruction::Idiv,
        Instruction::Irem,
        Instruction::Iand,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_int()?;
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_lmath_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Ladd,
        Instruction::Lsub,
        Instruction::Lmul,
        Instruction::Ldiv,
        Instruction::Lrem,
        Instruction::Land,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_long()?;
        stack.push_long()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_long().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_fmath_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Fadd,
        Instruction::Fsub,
        Instruction::Fmul,
        Instruction::Fdiv,
        Instruction::Frem,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_float()?;
        stack.push_float()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_float().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_dmath_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Dadd,
        Instruction::Dsub,
        Instruction::Dmul,
        Instruction::Ddiv,
        Instruction::Drem,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_double()?;
        stack.push_double()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_double().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_ineg() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Ineg)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_lneg() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Lneg)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_fneg() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::Fneg)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_dneg() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_double()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dneg)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_simulate_ibitwise_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Ishl,
        Instruction::Ishr,
        Instruction::Iushr,
        Instruction::Iand,
        Instruction::Ior,
        Instruction::Ixor,
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_int()?;
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_lbitshift_instructions() -> Result<()> {
    let instructions = vec![Instruction::Lshl, Instruction::Lshr, Instruction::Lushr];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_long()?;
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_long().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_lbitwise_instructions() -> Result<()> {
    let instructions = vec![Instruction::Land, Instruction::Lor, Instruction::Lxor];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_long()?;
        stack.push_long()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_long().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_i2l() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::I2l)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_i2f() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::I2f)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_i2d() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::I2d)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_simulate_l2i() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::L2i)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_l2f() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::L2f)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_l2d() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::L2d)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_simulate_f2i() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::F2i)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_f2l() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::F2l)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_f2d() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::F2d)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_double().is_ok());
    Ok(())
}

#[test]
fn test_simulate_d2i() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_double()?;
    simulate(&mut stack, &constant_pool, &Instruction::D2i)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_d2l() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_double()?;
    simulate(&mut stack, &constant_pool, &Instruction::D2l)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_long().is_ok());
    Ok(())
}

#[test]
fn test_simulate_d2f() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_double()?;
    simulate(&mut stack, &constant_pool, &Instruction::D2f)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_float().is_ok());
    Ok(())
}

#[test]
fn test_simulate_i2b() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::I2b)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_i2c() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::I2c)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_i2s() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::I2s)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_lcmp() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Lcmp)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_fcmp_instructions() -> Result<()> {
    let instructions = vec![Instruction::Fcmpl, Instruction::Fcmpg];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_float()?;
        stack.push_float()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_dcmp_instructions() -> Result<()> {
    let instructions = vec![Instruction::Dcmpl, Instruction::Dcmpg];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_double()?;
        stack.push_double()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_if_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Ifeq(3),
        Instruction::Ifne(3),
        Instruction::Iflt(3),
        Instruction::Ifge(3),
        Instruction::Ifgt(3),
        Instruction::Ifle(3),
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
fn test_simulate_if_icmp_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::If_icmpeq(3),
        Instruction::If_icmpne(3),
        Instruction::If_icmplt(3),
        Instruction::If_icmpge(3),
        Instruction::If_icmpgt(3),
        Instruction::If_icmple(3),
    ];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_int()?;
        stack.push_int()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_if_acmp_instructions() -> Result<()> {
    let instructions = vec![Instruction::If_acmpeq(3), Instruction::If_acmpne(3)];
    for instruction in instructions {
        let mut stack = TypeStack::new();
        let constant_pool = ConstantPool::new();
        stack.push_object()?;
        stack.push_object()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_jsr_instructions() -> Result<()> {
    let instructions = vec![Instruction::Jsr(3), Instruction::Jsr_w(3)];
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
fn test_simulate_switch_instructions() -> Result<()> {
    let instructions = vec![
        Instruction::Tableswitch(Box::new(TableSwitch {
            default: 3,
            low: 1,
            high: 2,
            offsets: vec![1; 2],
        })),
        Instruction::Lookupswitch(Box::new(LookupSwitch {
            default: 3,
            pairs: IndexMap::new(),
        })),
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
fn test_simulate_ireturn() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Ireturn)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_lreturn() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_long()?;
    simulate(&mut stack, &constant_pool, &Instruction::Lreturn)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_freturn() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_float()?;
    simulate(&mut stack, &constant_pool, &Instruction::Freturn)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_dreturn() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_double()?;
    simulate(&mut stack, &constant_pool, &Instruction::Dreturn)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_areturn() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Areturn)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_getstatic() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let field_ref_index = constant_pool.add_field_ref(class_index, "hashCode", "I")?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Getstatic(field_ref_index),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_putstatic() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let field_ref_index = constant_pool.add_field_ref(class_index, "hashCode", "I")?;
    stack.push_int()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Putstatic(field_ref_index),
    )?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_getfield() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let field_ref_index = constant_pool.add_field_ref(class_index, "hashCode", "I")?;
    stack.push_object()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Getfield(field_ref_index),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_putfield() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let field_ref_index = constant_pool.add_field_ref(class_index, "hashCode", "I")?;
    stack.push_object()?;
    stack.push_int()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Putfield(field_ref_index),
    )?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_invoke_virtual_or_special_return_int() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_method_ref(class_index, "foo", "(IF)I")?;
    let instructions = vec![
        Instruction::Invokevirtual(method_index),
        Instruction::Invokespecial(method_index),
    ];

    for instruction in instructions {
        let mut stack = TypeStack::new();
        stack.push_object()?;
        stack.push_int()?;
        stack.push_float()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 1);
        assert!(stack.pop_int().is_ok());
    }
    Ok(())
}

#[test]
fn test_simulate_invoke_virtual_or_special_instructions_return_void() -> Result<()> {
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_method_ref(class_index, "foo", "(IF)V")?;
    let instructions = vec![
        Instruction::Invokevirtual(method_index),
        Instruction::Invokespecial(method_index),
    ];

    for instruction in instructions {
        let mut stack = TypeStack::new();
        stack.push_object()?;
        stack.push_int()?;
        stack.push_float()?;
        simulate(&mut stack, &constant_pool, &instruction)?;
        assert_eq!(stack.len(), 0);
    }
    Ok(())
}

#[test]
fn test_simulate_invokestatic_method_ref() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_method_ref(class_index, "foo", "(IF)I")?;
    stack.push_int()?;
    stack.push_float()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Invokestatic(method_index),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_invokestatic_interface_method_ref() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_interface_method_ref(class_index, "foo", "(IF)I")?;
    stack.push_int()?;
    stack.push_float()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Invokestatic(method_index),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_invokestatic_invoke_dynamic_error() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_invoke_dynamic(class_index, "foo", "(IF)I")?;
    let result = simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Invokestatic(method_index),
    );
    assert!(result.is_err());
    Ok(())
}

#[test]
fn test_simulate_invokeinterface() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_interface_method_ref(class_index, "foo", "(IF)I")?;
    stack.push_object()?;
    stack.push_int()?;
    stack.push_float()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Invokeinterface(method_index, 0),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_invokedynamic() -> Result<()> {
    let mut stack = TypeStack::new();
    let mut constant_pool = ConstantPool::new();
    let class_index = constant_pool.add_class("java/lang/Object")?;
    let method_index = constant_pool.add_invoke_dynamic(class_index, "foo", "(IF)I")?;
    stack.push_int()?;
    stack.push_float()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Invokedynamic(method_index),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_new() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    simulate(&mut stack, &constant_pool, &Instruction::New(3))?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_newarray() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Newarray(ArrayType::Int),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_anewarray() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    simulate(&mut stack, &constant_pool, &Instruction::Anewarray(3))?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_arraylength() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Arraylength)?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_athrow() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Athrow)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_checkcast() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Checkcast(3))?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_instanceof() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Instanceof(3))?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_int().is_ok());
    Ok(())
}

#[test]
fn test_simulate_monitorenter() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Monitorenter)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_monitorexit() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Monitorexit)?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_multianewarray() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_int()?;
    stack.push_int()?;
    simulate(
        &mut stack,
        &constant_pool,
        &Instruction::Multianewarray(2, 2),
    )?;
    assert_eq!(stack.len(), 1);
    assert!(stack.pop_object().is_ok());
    Ok(())
}

#[test]
fn test_simulate_ifnull() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Ifnull(3))?;
    assert_eq!(stack.len(), 0);
    Ok(())
}

#[test]
fn test_simulate_ifnonnull() -> Result<()> {
    let mut stack = TypeStack::new();
    let constant_pool = ConstantPool::new();
    stack.push_object()?;
    simulate(&mut stack, &constant_pool, &Instruction::Ifnonnull(3))?;
    assert_eq!(stack.len(), 0);
    Ok(())
}
