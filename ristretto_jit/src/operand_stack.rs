use crate::Error::InternalError;
use crate::Result;
use ahash::AHashSet;
use cranelift::codegen::ir::{Block, BlockArg, Value};
use cranelift::frontend::FunctionBuilder;
use cranelift::prelude::{Type, types};

const POINTER_SIZE: i32 = 8;

/// Operand stack for the JIT compiler.
pub struct OperandStack {
    stack: Vec<Value>,
    // SSA identities keep reference categories through dup/swap and block resets.
    // These are compiler metadata, not runtime GC roots or payload pointers.
    references: AHashSet<Value>,
    ptr_type: Type,
}

impl OperandStack {
    /// Creates a new operand stack with the specified capacity using 64-bit reference pointers.
    pub fn with_capacity(capacity: u16) -> Self {
        Self::with_capacity_and_ptr(capacity, types::I64)
    }

    /// Creates a new operand stack with the specified capacity and target reference pointer type.
    pub(crate) fn with_capacity_and_ptr(capacity: u16, ptr_type: Type) -> Self {
        Self {
            stack: Vec::with_capacity(usize::from(capacity)),
            references: AHashSet::default(),
            ptr_type,
        }
    }

    pub(crate) fn ptr_type(&self) -> Type {
        self.ptr_type
    }

    pub(crate) fn capacity(&self) -> u16 {
        u16::try_from(self.stack.capacity()).unwrap_or(u16::MAX)
    }

    /// Pushes a value onto the stack.
    pub fn push(&mut self, value: Value) -> Result<()> {
        if self.stack.len() >= self.stack.capacity() {
            return Err(InternalError("OperandStack overflow".to_string()));
        }
        self.stack.push(value);
        Ok(())
    }

    /// Pushes a value of the specified type onto the stack.
    fn push_type(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        expected_type: Type,
        value: Value,
    ) -> Result<()> {
        let value_type = function_builder.func.dfg.value_type(value);
        if value_type != expected_type {
            return Err(InternalError(format!(
                "Expected {expected_type:?}, found {value_type:?}",
            )));
        }
        self.push(value)
    }

    /// Push an int value onto the operand stack.
    pub fn push_int(&mut self, function_builder: &FunctionBuilder<'_>, value: Value) -> Result<()> {
        self.push_type(function_builder, types::I32, value)
    }

    /// Push a long value onto the operand stack.
    pub fn push_long(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        value: Value,
    ) -> Result<()> {
        self.push_type(function_builder, types::I64, value)
    }

    /// Push a float value onto the operand stack.
    pub fn push_float(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        value: Value,
    ) -> Result<()> {
        self.push_type(function_builder, types::F32, value)
    }

    /// Push a double value onto the operand stack.
    pub fn push_double(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        value: Value,
    ) -> Result<()> {
        self.push_type(function_builder, types::F64, value)
    }

    /// Push an object reference (pointer) onto the operand stack.
    pub fn push_object(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        value: Value,
    ) -> Result<()> {
        self.push_type(function_builder, self.ptr_type, value)?;
        self.references.insert(value);
        Ok(())
    }

    pub(crate) fn mark_references(&mut self, values: impl IntoIterator<Item = Value>) {
        self.references.extend(values);
    }

    pub(crate) fn is_reference(&self, value: Value) -> bool {
        self.references.contains(&value)
    }

    /// Helper continuations create fresh SSA parameters for the current operands.
    /// Preserve their reference kinds before resetting the stack to those parameters.
    pub(crate) fn inherit_block_references(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        block: Block,
    ) -> Result<()> {
        let parameters = function_builder.func.dfg.block_params(block);
        if parameters.len() != self.stack.len() {
            return Err(InternalError(
                "continuation stack arity mismatch".to_owned(),
            ));
        }
        for (source, target) in self.stack.iter().zip(parameters) {
            if self.references.contains(source) {
                self.references.insert(*target);
            }
        }
        Ok(())
    }

    /// Pops a value from the stack.
    pub fn pop(&mut self) -> Result<Value> {
        let Some(value) = self.stack.pop() else {
            return Err(InternalError("OperandStack underflow".to_string()));
        };
        Ok(value)
    }

    /// Pop a value of the specified type from the stack.
    fn pop_type(
        &mut self,
        function_builder: &FunctionBuilder<'_>,
        expected_type: Type,
    ) -> Result<Value> {
        let value = self.pop()?;
        let value_type = function_builder.func.dfg.value_type(value);
        if value_type != expected_type {
            return Err(InternalError(format!(
                "Expected {expected_type:?}, found {value_type:?}",
            )));
        }
        Ok(value)
    }

    /// Pop an int from the operand stack.
    pub fn pop_int(&mut self, function_builder: &FunctionBuilder<'_>) -> Result<Value> {
        self.pop_type(function_builder, types::I32)
    }

    /// Pop a long from the operand stack.
    pub fn pop_long(&mut self, function_builder: &FunctionBuilder<'_>) -> Result<Value> {
        self.pop_type(function_builder, types::I64)
    }

    /// Pop a float from the operand stack.
    pub fn pop_float(&mut self, function_builder: &FunctionBuilder<'_>) -> Result<Value> {
        self.pop_type(function_builder, types::F32)
    }

    /// Pop a double from the operand stack.
    pub fn pop_double(&mut self, function_builder: &FunctionBuilder<'_>) -> Result<Value> {
        self.pop_type(function_builder, types::F64)
    }

    /// Pop an object reference (pointer) from the operand stack.
    pub fn pop_object(&mut self, function_builder: &FunctionBuilder<'_>) -> Result<Value> {
        self.pop_type(function_builder, self.ptr_type)
    }

    /// Returns the number of values on the stack.
    pub fn len(&self) -> usize {
        self.stack.len()
    }

    /// Returns true if the stack is empty.
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    /// Returns the values on the stack
    pub fn as_slice(&self) -> &[Value] {
        &self.stack
    }

    /// Returns the values on the stack as block arguments.
    pub fn as_block_arguments(&self) -> Vec<BlockArg> {
        self.stack
            .iter()
            .map(|value| BlockArg::Value(*value))
            .collect::<Vec<BlockArg>>()
    }

    /// Returns a vector of types based on the values in the stack.
    pub fn to_type_vec(&self, function_builder: &FunctionBuilder<'_>) -> Vec<Type> {
        self.stack
            .iter()
            .map(|value| function_builder.func.dfg.value_type(*value))
            .collect()
    }

    /// Snapshots the operand stack from bottom to top with each slot's exact `FastValueKind`.
    pub(crate) fn snapshot_typed(
        &self,
        function_builder: &FunctionBuilder<'_>,
    ) -> Vec<(crate::fast::abi::FastValueKind, Value)> {
        use crate::fast::abi::FastValueKind;
        self.stack
            .iter()
            .map(|&value| {
                let kind = if self.references.contains(&value) {
                    FastValueKind::Object
                } else {
                    match function_builder.func.dfg.value_type(value) {
                        types::I64 => FastValueKind::Long,
                        types::F32 => FastValueKind::Float,
                        types::F64 => FastValueKind::Double,
                        _ => FastValueKind::Int,
                    }
                };
                (kind, value)
            })
            .collect()
    }

    /// Sets the stack to the given values.
    pub fn reset(&mut self, function_builder: &FunctionBuilder<'_>) -> Result<()> {
        let Some(current_block) = function_builder.current_block() else {
            return Err(InternalError("No current block".to_string()));
        };
        let values = function_builder.block_params(current_block);
        // Retain the capacity of the original stack
        self.stack.clear();
        self.stack.extend(values);
        Ok(())
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::test::create_function_builder_contexts;
    use cranelift::frontend::FunctionBuilder;
    use cranelift::prelude::InstBuilder;

    #[test]
    fn test_push_and_pop() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().iconst(types::I32, 42);
        assert!(operand_stack.is_empty());
        operand_stack.push(value)?;
        assert_eq!(operand_stack.len(), 1);
        assert_eq!(operand_stack.pop()?, value);
        assert!(operand_stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_push_overflow() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().iconst(types::I32, 42);
        assert!(operand_stack.is_empty());
        operand_stack.push(value)?;
        assert_eq!(operand_stack.len(), 1);
        assert!(operand_stack.push(value).is_err());
        Ok(())
    }

    #[test]
    fn test_push_invalid_type() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().iconst(types::I32, 42);
        assert!(operand_stack.is_empty());
        assert!(
            operand_stack
                .push_type(&function_builder, types::F32, value)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn test_push_and_pop_int() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().iconst(types::I32, 42);
        assert!(operand_stack.is_empty());
        operand_stack.push_int(&function_builder, value)?;
        assert_eq!(operand_stack.len(), 1);
        assert_eq!(operand_stack.pop_int(&function_builder)?, value);
        assert!(operand_stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_push_and_pop_long() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().iconst(types::I64, 42);
        assert!(operand_stack.is_empty());
        operand_stack.push_long(&function_builder, value)?;
        assert_eq!(operand_stack.len(), 1);
        assert_eq!(operand_stack.pop_long(&function_builder)?, value);
        assert!(operand_stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_push_and_pop_float() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().f32const(42.1);
        assert!(operand_stack.is_empty());
        operand_stack.push_float(&function_builder, value)?;
        assert_eq!(operand_stack.len(), 1);
        assert_eq!(operand_stack.pop_float(&function_builder)?, value);
        assert!(operand_stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_push_and_pop_double() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().f64const(42.1);
        assert!(operand_stack.is_empty());
        operand_stack.push_double(&function_builder, value)?;
        assert_eq!(operand_stack.len(), 1);
        assert_eq!(operand_stack.pop_double(&function_builder)?, value);
        assert!(operand_stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_pop_underflow() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        assert!(operand_stack.is_empty());
        assert!(operand_stack.pop().is_err());
        Ok(())
    }

    #[test]
    fn test_pop_invalid_type() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let value = function_builder.ins().iconst(types::I32, 42);
        operand_stack.push(value)?;
        assert!(operand_stack.pop_long(&function_builder).is_err());
        Ok(())
    }

    #[test]
    fn test_as_slice() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(4);
        let int_value = function_builder.ins().iconst(types::I32, 42);
        let long_value = function_builder.ins().iconst(types::I64, 42);
        let float_value = function_builder.ins().f32const(42.1);
        let double_value = function_builder.ins().f64const(42.1);

        operand_stack.push(int_value)?;
        operand_stack.push(long_value)?;
        operand_stack.push(float_value)?;
        operand_stack.push(double_value)?;

        assert_eq!(
            operand_stack.as_slice(),
            &[int_value, long_value, float_value, double_value]
        );
        Ok(())
    }

    #[test]
    fn test_as_block_arguments() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(4);
        let int_value = function_builder.ins().iconst(types::I32, 42);
        let long_value = function_builder.ins().iconst(types::I64, 42);
        let float_value = function_builder.ins().f32const(42.1);
        let double_value = function_builder.ins().f64const(42.1);

        operand_stack.push(int_value)?;
        operand_stack.push(long_value)?;
        operand_stack.push(float_value)?;
        operand_stack.push(double_value)?;

        assert_eq!(
            operand_stack.as_block_arguments(),
            &[
                BlockArg::Value(int_value),
                BlockArg::Value(long_value),
                BlockArg::Value(float_value),
                BlockArg::Value(double_value),
            ]
        );
        Ok(())
    }

    #[test]
    fn test_to_type_vec() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(4);
        let int_value = function_builder.ins().iconst(types::I32, 42);
        let long_value = function_builder.ins().iconst(types::I64, 42);
        let float_value = function_builder.ins().f32const(42.1);
        let double_value = function_builder.ins().f64const(42.1);

        operand_stack.push(int_value)?;
        operand_stack.push(long_value)?;
        operand_stack.push(float_value)?;
        operand_stack.push(double_value)?;

        let types = operand_stack.to_type_vec(&function_builder);
        assert_eq!(types.len(), 4);
        assert_eq!(types, vec![types::I32, types::I64, types::F32, types::F64]);
        Ok(())
    }

    #[test]
    fn test_reset() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let mut operand_stack = OperandStack::with_capacity(1);
        let int_value = function_builder.ins().iconst(types::I32, 42);

        operand_stack.push(int_value)?;
        assert_eq!(operand_stack.len(), 1);
        operand_stack.reset(&function_builder)?;
        assert!(operand_stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_reset_no_current_block_error() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let mut operand_stack = OperandStack::with_capacity(1);
        assert!(operand_stack.reset(&function_builder).is_err());
        Ok(())
    }

    #[test]
    fn test_inherit_block_references_and_arity_mismatch() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut fb = FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let entry = fb.create_block();
        let cont = fb.create_block();
        fb.append_block_param(cont, types::I64);
        fb.append_block_param(cont, types::I32);
        let bad_cont = fb.create_block();
        fb.append_block_param(bad_cont, types::I64);
        fb.switch_to_block(entry);

        let mut stack = OperandStack::with_capacity(2);
        let obj = fb.ins().iconst(types::I64, 0);
        let num = fb.ins().iconst(types::I32, 7);
        stack.push_object(&fb, obj)?;
        stack.push_int(&fb, num)?;

        assert!(stack.inherit_block_references(&fb, bad_cont).is_err());
        stack.inherit_block_references(&fb, cont)?;
        let params = fb.func.dfg.block_params(cont);
        let [p0, p1] = *params else {
            panic!("expected 2 block params");
        };
        assert!(stack.is_reference(p0));
        assert!(!stack.is_reference(p1));
        Ok(())
    }
}
