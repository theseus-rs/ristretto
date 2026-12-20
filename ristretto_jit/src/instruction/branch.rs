use crate::Error::InvalidBlockAddress;
use crate::Result;
use crate::operand_stack::OperandStack;
use ahash::AHashMap;
use cranelift::frontend::{FunctionBuilder, Switch};
use cranelift::prelude::{Block, InstBuilder, IntCC, types};
use ristretto_classfile::attributes::{LookupSwitch, TableSwitch};

const SHORT_BRANCH_BYTES: usize = size_of::<u8>() + size_of::<i16>();

/// # References
///
/// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
pub(crate) fn ifeq(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let value2 = function_builder.ins().iconst(types::I32, 0);
    let condition_value = function_builder.ins().icmp(IntCC::Equal, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
pub(crate) fn ifne(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let value2 = function_builder.ins().iconst(types::I32, 0);
    let condition_value = function_builder.ins().icmp(IntCC::NotEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
pub(crate) fn iflt(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let value2 = function_builder.ins().iconst(types::I32, 0);
    let condition_value = function_builder
        .ins()
        .icmp(IntCC::SignedLessThan, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
pub(crate) fn ifge(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let value2 = function_builder.ins().iconst(types::I32, 0);
    let condition_value =
        function_builder
            .ins()
            .icmp(IntCC::SignedGreaterThanOrEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
pub(crate) fn ifgt(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let value2 = function_builder.ins().iconst(types::I32, 0);
    let condition_value = function_builder
        .ins()
        .icmp(IntCC::SignedGreaterThan, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
pub(crate) fn ifle(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let value2 = function_builder.ins().iconst(types::I32, 0);
    let condition_value = function_builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
pub(crate) fn if_icmpeq(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value = function_builder.ins().icmp(IntCC::Equal, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
pub(crate) fn if_icmpne(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value = function_builder.ins().icmp(IntCC::NotEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
pub(crate) fn if_icmplt(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(else_address))?;

    let condition_value = function_builder
        .ins()
        .icmp(IntCC::SignedLessThan, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
pub(crate) fn if_icmpge(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value =
        function_builder
            .ins()
            .icmp(IntCC::SignedGreaterThanOrEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
pub(crate) fn if_icmpgt(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value = function_builder
        .ins()
        .icmp(IntCC::SignedGreaterThan, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
pub(crate) fn if_icmple(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value = function_builder
        .ins()
        .icmp(IntCC::SignedLessThanOrEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_acmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_acmp_cond)
pub(crate) fn if_acmpeq(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value = function_builder.ins().icmp(IntCC::Equal, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.if_acmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_acmp_cond)
pub(crate) fn if_acmpne(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value2 = stack.pop()?;
    let value1 = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let condition_value = function_builder.ins().icmp(IntCC::NotEqual, value1, value2);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ifnull](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ifnull)
pub(crate) fn ifnull(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let null = function_builder.ins().iconst(stack.ptr_type(), 0);
    let condition_value = function_builder.ins().icmp(IntCC::Equal, value, null);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.ifnonnull](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ifnonnull)
pub(crate) fn ifnonnull(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let value = stack.pop()?;
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;

    let then_block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_address = program_counter
        .checked_add(SHORT_BRANCH_BYTES)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let else_block = blocks
        .get(&else_address)
        .ok_or_else(|| InvalidBlockAddress(address))?;

    let null = function_builder.ins().iconst(stack.ptr_type(), 0);
    let condition_value = function_builder.ins().icmp(IntCC::NotEqual, value, null);
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().brif(
        condition_value,
        *then_block,
        &block_arguments,
        *else_block,
        &block_arguments,
    );
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.goto](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.goto)
pub(crate) fn goto(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i16,
) -> Result<()> {
    let address = i32::from(address);
    goto_w(function_builder, blocks, stack, program_counter, address)
}

/// # References
///
/// - [JVMS §6.5.goto_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.goto_w)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
pub(crate) fn goto_w(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    address: i32,
) -> Result<()> {
    let address = usize::try_from(i64::try_from(program_counter)? + i64::from(address))?;
    let block = blocks
        .get(&address)
        .ok_or_else(|| InvalidBlockAddress(address))?;
    let block_arguments = stack.as_block_arguments();
    function_builder.ins().jump(*block, &block_arguments);
    stack.reset(function_builder)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.tableswitch](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.tableswitch)
pub(crate) fn tableswitch(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    table_switch: &TableSwitch,
) -> Result<()> {
    let cases = table_switch
        .offsets
        .iter()
        .enumerate()
        .map(|(index, &offset)| {
            let key = i32::try_from(i64::from(table_switch.low) + i64::try_from(index)?)?;
            Ok((key, offset))
        })
        .collect::<Result<Vec<_>>>()?;
    emit_switch(
        function_builder,
        blocks,
        stack,
        program_counter,
        table_switch.default,
        cases,
    )
}

/// # References
///
/// - [JVMS §6.5.lookupswitch](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lookupswitch)
pub(crate) fn lookupswitch(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    lookup_switch: &LookupSwitch,
) -> Result<()> {
    emit_switch(
        function_builder,
        blocks,
        stack,
        program_counter,
        lookup_switch.default,
        lookup_switch
            .pairs
            .iter()
            .map(|(&key, &offset)| (key, offset)),
    )
}

/// Cranelift's Switch has no block arguments. Forward through one block per
/// distinct destination to preserve all operands below the consumed key. Those
/// SSA values dominate the forwarding blocks; no new reference kinds are needed.
fn emit_switch(
    function_builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    stack: &mut OperandStack,
    program_counter: usize,
    default: i32,
    cases: impl IntoIterator<Item = (i32, i32)>,
) -> Result<()> {
    let index = stack.pop_int(function_builder)?;
    let arguments = stack.as_block_arguments();
    let mut forwarding = std::collections::BTreeMap::new();
    let mut target = |offset: i32| -> Result<Block> {
        let address = usize::try_from(i64::try_from(program_counter)? + i64::from(offset))?;
        let Some(&block) = blocks.get(&address) else {
            return Err(InvalidBlockAddress(address));
        };
        if arguments.is_empty() {
            Ok(block)
        } else {
            Ok(*forwarding
                .entry(address)
                .or_insert_with(|| function_builder.create_block()))
        }
    };
    let mut switch = Switch::new();
    for (key, offset) in cases {
        // Switch matches unsigned register bits; preserve negative Java int keys
        // as their exact 32-bit representation rather than converting their sign.
        let key = u128::from(u32::from_ne_bytes(key.to_ne_bytes()));
        switch.set_entry(key, target(offset)?);
    }
    let default_block = target(default)?;
    switch.emit(function_builder, index, default_block);
    for (address, block) in forwarding {
        let Some(&target) = blocks.get(&address) else {
            return Err(InvalidBlockAddress(address));
        };
        function_builder.switch_to_block(block);
        function_builder.ins().jump(target, &arguments);
    }
    Ok(())
}
