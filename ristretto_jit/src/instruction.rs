//! # JVM Instruction Module
//!
//! Lowering helpers for scalar, stack, branch, conversion, field-descriptor, and call-signature
//! JVM bytecode operations shared by `FastCompiler`.

mod branch;
mod convert;
mod debug;
mod double;
mod field;
mod float;
mod integer;
mod invoke;
mod long;
mod nop;
mod push;
mod reference;
mod stack;
mod wide;

pub(crate) use branch::*;
pub(crate) use convert::*;
pub(crate) use debug::*;
pub(crate) use double::*;
pub(crate) use field::*;
pub(crate) use float::*;
pub(crate) use integer::*;
pub(crate) use invoke::*;
pub(crate) use long::*;
pub(crate) use nop::*;
pub(crate) use push::*;
pub(crate) use reference::*;
pub(crate) use stack::*;
pub(crate) use wide::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::InvalidBlockAddress;
    use crate::Result;
    use crate::control_flow_graph::StackType;
    use crate::local_variables::LocalVariables;
    use crate::operand_stack::OperandStack;
    use ahash::AHashMap;
    use cranelift::codegen::ir::Function;
    use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift::prelude::{InstBuilder, types};
    use ristretto_classfile::attributes::{LookupSwitch, TableSwitch};
    use ristretto_classfile::{ConstantPool, JavaStr};

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises all uncovered float, double, long, integer, reference, convert, stack, and debug helpers"
    )]
    fn test_instruction_helpers_scalar_wide_stack_and_debug() -> Result<()> {
        let mut function = Function::new();
        let mut fn_ctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut function, &mut fn_ctx);
        let entry = b.create_block();
        b.switch_to_block(entry);

        let mut locals = LocalVariables::new();
        for idx in [0usize, 1, 2, 3, 256] {
            locals.declare(&mut b, idx, StackType::Primitive(types::I32));
            locals.declare(&mut b, idx, StackType::Primitive(types::I64));
            locals.declare(&mut b, idx, StackType::Primitive(types::F32));
            locals.declare(&mut b, idx, StackType::Primitive(types::F64));
            locals.declare(&mut b, idx, StackType::Reference);
        }
        let mut stack = OperandStack::with_capacity(16);

        // Float: fconst, fload_w, fstore_w, fstore_0..3, fneg, fcmpl, fcmpg
        fconst_1(&mut b, &mut stack)?;
        fstore_0(&mut b, &locals, &mut stack)?;
        fconst_2(&mut b, &mut stack)?;
        fstore_1(&mut b, &locals, &mut stack)?;
        fconst_0(&mut b, &mut stack)?;
        fstore_2(&mut b, &locals, &mut stack)?;
        fconst_1(&mut b, &mut stack)?;
        fstore_3(&mut b, &locals, &mut stack)?;
        fload_0(&mut b, &locals, &mut stack)?;
        fstore_w(&mut b, &locals, &mut stack, 256)?;
        fload_w(&mut b, &locals, &mut stack, 256)?;
        fneg(&mut b, &mut stack)?;
        fload_1(&mut b, &locals, &mut stack)?;
        fcmpl(&mut b, &mut stack)?;
        pop(&mut stack)?;
        fload_2(&mut b, &locals, &mut stack)?;
        fload_3(&mut b, &locals, &mut stack)?;
        fcmpg(&mut b, &mut stack)?;
        pop(&mut stack)?;

        // Double: dload_w, dstore_w, dcmpl
        dconst_1(&mut b, &mut stack)?;
        dstore_w(&mut b, &locals, &mut stack, 256)?;
        dload_w(&mut b, &locals, &mut stack, 256)?;
        dconst_0(&mut b, &mut stack)?;
        dcmpl(&mut b, &mut stack)?;
        pop(&mut stack)?;

        // Long: lload_w, lstore_w, lcmp
        lconst_1(&mut b, &mut stack)?;
        lstore_w(&mut b, &locals, &mut stack, 256)?;
        lload_w(&mut b, &locals, &mut stack, 256)?;
        lconst_0(&mut b, &mut stack)?;
        lcmp(&mut b, &mut stack)?;
        pop(&mut stack)?;

        // Integer: iload_w, istore_w
        iconst_1(&mut b, &mut stack)?;
        istore_w(&mut b, &locals, &mut stack, 256)?;
        iload_w(&mut b, &locals, &mut stack, 256)?;
        pop(&mut stack)?;

        // Reference: aload_ref_w, astore_ref_w
        let null_ref = b.ins().iconst(types::I64, 0);
        stack.push_object(&b, null_ref)?;
        astore_ref_w(&mut b, &locals, &mut stack, 256)?;
        aload_ref_w(&mut b, &locals, &mut stack, 256)?;
        pop(&mut stack)?;

        // Convert: f2l, d2f
        fconst_2(&mut b, &mut stack)?;
        f2l(&mut b, &mut stack)?;
        pop(&mut stack)?;
        dconst_1(&mut b, &mut stack)?;
        d2f(&mut b, &mut stack)?;
        pop(&mut stack)?;

        // Stack ops: pop2 (cat1+cat1), dup2 (cat2), dup2_x1 (cat1+cat1+cat1),
        // dup2_x2 (form 1: 4x cat1; form 2: cat2 + cat1 + cat1), swap
        iconst_1(&mut b, &mut stack)?;
        iconst_2(&mut b, &mut stack)?;
        swap(&mut stack)?;
        pop2(&b, &mut stack)?;

        lconst_1(&mut b, &mut stack)?;
        dup2(&b, &mut stack)?;
        pop(&mut stack)?;
        pop(&mut stack)?;

        iconst_1(&mut b, &mut stack)?;
        iconst_2(&mut b, &mut stack)?;
        iconst_3(&mut b, &mut stack)?;
        dup2_x1(&b, &mut stack)?;
        for _ in 0..5 {
            pop(&mut stack)?;
        }

        // dup2_x2 form 1 (v1, v2, v3, v4 all cat1)
        iconst_1(&mut b, &mut stack)?;
        iconst_2(&mut b, &mut stack)?;
        iconst_3(&mut b, &mut stack)?;
        iconst_4(&mut b, &mut stack)?;
        dup2_x2(&b, &mut stack)?;
        for _ in 0..6 {
            pop(&mut stack)?;
        }

        // dup2_x2 form 2 (v1 cat2, v2 cat1, v3 cat1)
        iconst_1(&mut b, &mut stack)?;
        iconst_2(&mut b, &mut stack)?;
        lconst_1(&mut b, &mut stack)?;
        dup2_x2(&b, &mut stack)?;
        for _ in 0..4 {
            pop(&mut stack)?;
        }

        // Debug no-op instructions
        breakpoint(&mut b, &mut stack);
        impdep1(&mut b, &mut stack);
        impdep2(&mut b, &mut stack);

        // FieldKind bits/value/from_descriptor edge cases (Float, Double, 32-bit Object, empty & invalid)
        let f_val = b.ins().f32const(1.0);
        let d_val = b.ins().f64const(2.0);
        let o32 = b.ins().iconst(types::I32, 42);
        let _ = FieldKind::Float.bits(&mut b, f_val);
        let _ = FieldKind::Double.bits(&mut b, d_val);
        let o_bits = FieldKind::Object.bits(&mut b, o32);
        let _ = FieldKind::Object.value(&mut b, types::I32, o_bits);
        assert!(FieldKind::from_descriptor(&JavaStr::cow_from_str("")).is_err());
        assert!(FieldKind::from_descriptor(&JavaStr::cow_from_str("V")).is_err());

        // invoke::call_signature invalid constant pool index type
        let mut pool = ConstantPool::default();
        let utf8_idx = pool.add_utf8("not_a_method_ref")?;
        assert!(call_signature(&pool, CallTarget::Virtual(utf8_idx)).is_err());
        assert!(call_signature(&pool, CallTarget::Interface(utf8_idx, 1)).is_err());

        b.ins().return_(&[]);
        b.seal_all_blocks();
        b.finalize(cranelift::codegen::isa::TargetFrontendConfig {
            default_call_conv: cranelift::codegen::isa::CallConv::SystemV,
            pointer_width: target_lexicon::PointerWidth::U64,
            page_size_align_log2: 12,
        });
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "tests invalid block address error paths across all branch helpers"
    )]
    fn test_branch_helpers_invalid_block_addresses() -> Result<()> {
        type SingleBranchFn = fn(
            &mut FunctionBuilder<'_>,
            &AHashMap<usize, cranelift::prelude::Block>,
            &mut OperandStack,
            usize,
            i16,
        ) -> Result<()>;

        let mut function = Function::new();
        let mut fn_ctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut function, &mut fn_ctx);
        let entry = b.create_block();
        let target_blk = b.create_block();
        b.switch_to_block(entry);
        let mut stack = OperandStack::with_capacity(8);

        let empty_blocks = AHashMap::default();
        let mut only_then = AHashMap::default();
        only_then.insert(10usize, target_blk);

        let unary_int_branches: [SingleBranchFn; 6] = [ifeq, ifne, iflt, ifge, ifgt, ifle];
        for branch_fn in unary_int_branches {
            let v = b.ins().iconst(types::I32, 0);
            // Missing then block
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &empty_blocks, &mut stack, 0, 10),
                Err(InvalidBlockAddress(10))
            ));
            // Missing else block
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &only_then, &mut stack, 0, 10),
                Err(InvalidBlockAddress(_))
            ));
        }

        let binary_int_branches: [SingleBranchFn; 6] = [
            if_icmpeq, if_icmpne, if_icmplt, if_icmpge, if_icmpgt, if_icmple,
        ];
        for branch_fn in binary_int_branches {
            let v = b.ins().iconst(types::I32, 0);
            stack.push(v)?;
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &empty_blocks, &mut stack, 0, 10),
                Err(InvalidBlockAddress(10))
            ));
            stack.push(v)?;
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &only_then, &mut stack, 0, 10),
                Err(InvalidBlockAddress(_))
            ));
        }

        let binary_ref_branches: [SingleBranchFn; 2] = [if_acmpeq, if_acmpne];
        for branch_fn in binary_ref_branches {
            let v = b.ins().iconst(types::I64, 0);
            stack.push(v)?;
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &empty_blocks, &mut stack, 0, 10),
                Err(InvalidBlockAddress(10))
            ));
            stack.push(v)?;
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &only_then, &mut stack, 0, 10),
                Err(InvalidBlockAddress(_))
            ));
        }

        let unary_ref_branches: [SingleBranchFn; 2] = [ifnull, ifnonnull];
        for branch_fn in unary_ref_branches {
            let v = b.ins().iconst(types::I64, 0);
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &empty_blocks, &mut stack, 0, 10),
                Err(InvalidBlockAddress(10))
            ));
            stack.push(v)?;
            assert!(matches!(
                branch_fn(&mut b, &only_then, &mut stack, 0, 10),
                Err(InvalidBlockAddress(_))
            ));
        }

        // goto_w missing target
        assert!(matches!(
            goto_w(&mut b, &empty_blocks, &mut stack, 0, 10),
            Err(InvalidBlockAddress(10))
        ));

        // tableswitch & lookupswitch missing target
        let v = b.ins().iconst(types::I32, 0);
        stack.push(v)?;
        let ts = TableSwitch {
            default: 20,
            low: 0,
            high: 0,
            offsets: vec![10],
        };
        assert!(matches!(
            tableswitch(&mut b, &empty_blocks, &mut stack, 0, &ts),
            Err(InvalidBlockAddress(10))
        ));
        stack.push(v)?;
        let ls = LookupSwitch {
            default: 20,
            pairs: indexmap::IndexMap::from([(1, 10)]),
        };
        assert!(matches!(
            lookupswitch(&mut b, &only_then, &mut stack, 0, &ls),
            Err(InvalidBlockAddress(20))
        ));

        b.ins().return_(&[]);
        b.switch_to_block(target_blk);
        b.ins().return_(&[]);
        b.seal_all_blocks();
        b.finalize(cranelift::codegen::isa::TargetFrontendConfig {
            default_call_conv: cranelift::codegen::isa::CallConv::SystemV,
            pointer_width: target_lexicon::PointerWidth::U64,
            page_size_align_log2: 12,
        });
        Ok(())
    }
}
