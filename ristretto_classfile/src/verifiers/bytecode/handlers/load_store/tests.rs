use super::{
    dispatch_load_store, handle_aload, handle_astore, handle_dload, handle_dstore, handle_fload,
    handle_fstore, handle_iload, handle_istore, handle_lload, handle_lstore,
};
use crate::attributes::Instruction;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::verifiers::bytecode::type_system::VerificationType;
use std::sync::Arc;

mod array;

#[test]
fn test_iload_success() {
    let mut frame = Frame::new(5, 10);
    frame.set_local(2, VerificationType::Integer).unwrap();

    handle_iload(&mut frame, 2).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_iload_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.set_local(2, VerificationType::Float).unwrap();

    let result = handle_iload(&mut frame, 2);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("expected int"));
}

#[test]
fn test_lload_success() {
    let mut frame = Frame::new(5, 10);
    frame
        .set_local_category2(1, VerificationType::Long)
        .unwrap();

    handle_lload(&mut frame, 1).unwrap();
    assert_eq!(frame.stack_depth(), 2);
}

#[test]
fn test_lload_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame
        .set_local_category2(1, VerificationType::Double)
        .unwrap();

    let result = handle_lload(&mut frame, 1);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("expected long"));
}

#[test]
fn test_fload_success() {
    let mut frame = Frame::new(5, 10);
    frame.set_local(0, VerificationType::Float).unwrap();

    handle_fload(&mut frame, 0).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Float);
}

#[test]
fn test_fload_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.set_local(0, VerificationType::Integer).unwrap();

    let result = handle_fload(&mut frame, 0);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("expected float"));
}

#[test]
fn test_dload_success() {
    let mut frame = Frame::new(5, 10);
    frame
        .set_local_category2(0, VerificationType::Double)
        .unwrap();

    handle_dload(&mut frame, 0).unwrap();
    assert_eq!(frame.stack_depth(), 2);
}

#[test]
fn test_dload_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame
        .set_local_category2(0, VerificationType::Long)
        .unwrap();

    let result = handle_dload(&mut frame, 0);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("expected double"));
}

#[test]
fn test_aload_success() {
    let mut frame = Frame::new(5, 10);
    frame
        .set_local(0, VerificationType::java_lang_object())
        .unwrap();

    handle_aload(&mut frame, 0).unwrap();
    assert!(frame.peek().unwrap().is_reference());
}

#[test]
fn test_aload_null_success() {
    let mut frame = Frame::new(5, 10);
    frame.set_local(0, VerificationType::Null).unwrap();

    handle_aload(&mut frame, 0).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Null);
}

#[test]
fn test_aload_not_reference_fails() {
    let mut frame = Frame::new(5, 10);
    frame.set_local(0, VerificationType::Integer).unwrap();

    let result = handle_aload(&mut frame, 0);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected reference")
    );
}

#[test]
fn test_istore_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_istore(&mut frame, 3).unwrap();
    assert_eq!(*frame.get_local(3).unwrap(), VerificationType::Integer);
}

#[test]
fn test_istore_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let result = handle_istore(&mut frame, 3);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int on stack")
    );
}

#[test]
fn test_lstore_success() {
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Long).unwrap();

    handle_lstore(&mut frame, 1).unwrap();
    assert_eq!(*frame.get_local(1).unwrap(), VerificationType::Long);
}

#[test]
fn test_lstore_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Double).unwrap();

    let result = handle_lstore(&mut frame, 1);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected long on stack")
    );
}

#[test]
fn test_fstore_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    handle_fstore(&mut frame, 2).unwrap();
    assert_eq!(*frame.get_local(2).unwrap(), VerificationType::Float);
}

#[test]
fn test_fstore_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_fstore(&mut frame, 2);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected float on stack")
    );
}

#[test]
fn test_dstore_success() {
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Double).unwrap();

    handle_dstore(&mut frame, 0).unwrap();
    assert_eq!(*frame.get_local(0).unwrap(), VerificationType::Double);
}

#[test]
fn test_dstore_wrong_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Long).unwrap();

    let result = handle_dstore(&mut frame, 0);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected double on stack")
    );
}

#[test]
fn test_astore_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    handle_astore(&mut frame, 1).unwrap();
    assert!(frame.get_local(1).unwrap().is_reference());
}

#[test]
fn test_astore_null_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Null).unwrap();

    handle_astore(&mut frame, 1).unwrap();
    assert_eq!(*frame.get_local(1).unwrap(), VerificationType::Null);
}

#[test]
fn test_astore_not_reference_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_astore(&mut frame, 1);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected reference on stack")
    );
}

#[test]
fn test_dispatch_iload_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.set_local(0, VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Iload_0, &mut frame, &ctx).unwrap();
    assert!(handled);
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_dispatch_aload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .set_local(2, VerificationType::java_lang_object())
        .unwrap();

    let handled = dispatch_load_store(&Instruction::Aload(2), &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_istore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Istore(3), &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_non_load_store() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let handled = dispatch_load_store(&Instruction::Nop, &mut frame, &ctx).unwrap();
    assert!(!handled);
}

#[test]
fn test_dispatch_lload_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .set_local_category2(0, VerificationType::Long)
        .unwrap();

    let handled = dispatch_load_store(&Instruction::Lload_0, &mut frame, &ctx).unwrap();
    assert!(handled);
    assert_eq!(frame.stack_depth(), 2);
}

#[test]
fn test_dispatch_fload_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.set_local(0, VerificationType::Float).unwrap();

    let handled = dispatch_load_store(&Instruction::Fload_0, &mut frame, &ctx).unwrap();
    assert!(handled);
    assert_eq!(*frame.peek().unwrap(), VerificationType::Float);
}

#[test]
fn test_dispatch_dload_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .set_local_category2(0, VerificationType::Double)
        .unwrap();

    let handled = dispatch_load_store(&Instruction::Dload_0, &mut frame, &ctx).unwrap();
    assert!(handled);
    assert_eq!(frame.stack_depth(), 2);
}

#[test]
fn test_dispatch_aload_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .set_local(0, VerificationType::java_lang_object())
        .unwrap();

    let handled = dispatch_load_store(&Instruction::Aload_0, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_lstore_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Long).unwrap();

    let handled = dispatch_load_store(&Instruction::Lstore_0, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_fstore_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let handled = dispatch_load_store(&Instruction::Fstore_0, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_dstore_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Double).unwrap();

    let handled = dispatch_load_store(&Instruction::Dstore_0, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_astore_0() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    let handled = dispatch_load_store(&Instruction::Astore_0, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_iaload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Iaload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_laload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Laload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_faload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Faload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_daload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Daload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_aaload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(
            VerificationType::java_lang_object(),
        )))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Aaload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_baload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Byte)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Baload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_caload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Char)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Caload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_saload() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Short)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Saload, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_iastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Iastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_lastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push_category2(VerificationType::Long).unwrap();

    let handled = dispatch_load_store(&Instruction::Lastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_fastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let handled = dispatch_load_store(&Instruction::Fastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_dastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push_category2(VerificationType::Double).unwrap();

    let handled = dispatch_load_store(&Instruction::Dastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_aastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(
            VerificationType::java_lang_object(),
        )))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_object()).unwrap();

    let handled = dispatch_load_store(&Instruction::Aastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_bastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Byte)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Bastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_castore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Char)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Castore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_sastore() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Arc::new(VerificationType::Short)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let handled = dispatch_load_store(&Instruction::Sastore, &mut frame, &ctx).unwrap();
    assert!(handled);
}

#[test]
fn test_dispatch_load_variants() {
    let ctx = MockContext::PERMISSIVE;

    for instruction in [
        Instruction::Iload(2),
        Instruction::Iload_w(2),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::Iload_2,
        Instruction::Iload_3,
    ] {
        let mut frame = Frame::new(6, 10);
        for index in 0..4 {
            frame.set_local(index, VerificationType::Integer).unwrap();
        }
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for (instruction, index) in [
        (Instruction::Lload(2), 2),
        (Instruction::Lload_w(2), 2),
        (Instruction::Lload_0, 0),
        (Instruction::Lload_1, 1),
        (Instruction::Lload_2, 2),
        (Instruction::Lload_3, 3),
    ] {
        let mut frame = Frame::new(6, 10);
        frame
            .set_local_category2(index, VerificationType::Long)
            .unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for instruction in [
        Instruction::Fload(2),
        Instruction::Fload_w(2),
        Instruction::Fload_0,
        Instruction::Fload_1,
        Instruction::Fload_2,
        Instruction::Fload_3,
    ] {
        let mut frame = Frame::new(6, 10);
        for index in 0..4 {
            frame.set_local(index, VerificationType::Float).unwrap();
        }
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for (instruction, index) in [
        (Instruction::Dload(2), 2),
        (Instruction::Dload_w(2), 2),
        (Instruction::Dload_0, 0),
        (Instruction::Dload_1, 1),
        (Instruction::Dload_2, 2),
        (Instruction::Dload_3, 3),
    ] {
        let mut frame = Frame::new(6, 10);
        frame
            .set_local_category2(index, VerificationType::Double)
            .unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for instruction in [
        Instruction::Aload(2),
        Instruction::Aload_w(2),
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Aload_2,
        Instruction::Aload_3,
    ] {
        let mut frame = Frame::new(6, 10);
        for index in 0..4 {
            frame
                .set_local(index, VerificationType::java_lang_object())
                .unwrap();
        }
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }
}

#[test]
fn test_dispatch_store_variants() {
    let ctx = MockContext::PERMISSIVE;

    for instruction in [
        Instruction::Istore(2),
        Instruction::Istore_w(2),
        Instruction::Istore_0,
        Instruction::Istore_1,
        Instruction::Istore_2,
        Instruction::Istore_3,
    ] {
        let mut frame = Frame::new(6, 10);
        frame.push(VerificationType::Integer).unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for instruction in [
        Instruction::Lstore(2),
        Instruction::Lstore_w(2),
        Instruction::Lstore_0,
        Instruction::Lstore_1,
        Instruction::Lstore_2,
        Instruction::Lstore_3,
    ] {
        let mut frame = Frame::new(6, 10);
        frame.push_category2(VerificationType::Long).unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for instruction in [
        Instruction::Fstore(2),
        Instruction::Fstore_w(2),
        Instruction::Fstore_0,
        Instruction::Fstore_1,
        Instruction::Fstore_2,
        Instruction::Fstore_3,
    ] {
        let mut frame = Frame::new(6, 10);
        frame.push(VerificationType::Float).unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for instruction in [
        Instruction::Dstore(2),
        Instruction::Dstore_w(2),
        Instruction::Dstore_0,
        Instruction::Dstore_1,
        Instruction::Dstore_2,
        Instruction::Dstore_3,
    ] {
        let mut frame = Frame::new(6, 10);
        frame.push_category2(VerificationType::Double).unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }

    for instruction in [
        Instruction::Astore(2),
        Instruction::Astore_w(2),
        Instruction::Astore_0,
        Instruction::Astore_1,
        Instruction::Astore_2,
        Instruction::Astore_3,
    ] {
        let mut frame = Frame::new(6, 10);
        frame.push(VerificationType::java_lang_object()).unwrap();
        assert!(dispatch_load_store(&instruction, &mut frame, &ctx).unwrap());
    }
}
