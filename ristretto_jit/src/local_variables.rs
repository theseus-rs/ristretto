use crate::Error::{InternalError, InvalidLocalVariableIndex};
use crate::Result;
use crate::control_flow_graph::StackType;
use ahash::AHashMap;
use cranelift::frontend::FunctionBuilder;
use cranelift::prelude::{InstBuilder, Value, Variable, types};

/// Represents the local variables in a frame.
#[derive(Clone, Debug)]
pub struct LocalVariables {
    // A JVM slot may be reused for unrelated types. Keep distinct SSA variables
    // even when the machine types coincide (reference and long both use I64 on 64-bit,
    // or reference and int both use I32 on wasm32).
    variables: AHashMap<(usize, StackType), Variable>,
    // Read-only parameter/local slots that are never written by any `*store` or `iinc`
    // instruction in the method: returning their exact entry SSA `Value` directly avoids
    // spurious unsealed-block phis and preserves `BarrierElisionState` facts across blocks.
    immutable: AHashMap<(usize, StackType), Value>,
    ptr_type: cranelift::prelude::Type,
}

impl LocalVariables {
    /// Stable cell order for saving/restoring typed SSA locals between native slices.
    pub(crate) fn continuation_variables(&self) -> Vec<(Variable, cranelift::prelude::Type)> {
        let mut variables: Vec<_> = self
            .variables
            .iter()
            .map(|((_, kind), variable)| (*variable, kind.machine_type_for(self.ptr_type)))
            .collect();
        variables.sort_unstable_by_key(|(variable, _)| variable.as_u32());
        variables
    }

    /// Create a new local variables container using 64-bit reference pointers.
    pub fn new() -> Self {
        Self::new_for_ptr(types::I64)
    }

    /// Create a new local variables container parameterized by target reference pointer type.
    pub(crate) fn new_for_ptr(ptr_type: cranelift::prelude::Type) -> Self {
        Self {
            variables: AHashMap::default(),
            immutable: AHashMap::default(),
            ptr_type,
        }
    }

    pub(crate) fn reference_indices(&self) -> Vec<usize> {
        let mut indices = self
            .variables
            .keys()
            .chain(self.immutable.keys())
            .filter_map(|(index, kind)| (*kind == StackType::Reference).then_some(*index))
            .collect::<Vec<_>>();
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    /// Returns `true` if `(index, kind)` is declared (either mutable or immutable).
    #[inline]
    pub(crate) fn has_slot(&self, index: usize, kind: StackType) -> bool {
        self.immutable.contains_key(&(index, kind)) || self.variables.contains_key(&(index, kind))
    }

    /// Returns `true` if `(index, kind)` is declared as a mutable SSA variable.
    #[inline]
    pub(crate) fn has_mutable(&self, index: usize, kind: StackType) -> bool {
        self.variables.contains_key(&(index, kind))
    }

    /// Declares a read-only SSA value for `(index, kind)` that is never written after entry.
    pub(crate) fn declare_immutable(&mut self, index: usize, kind: StackType, value: Value) {
        self.immutable.insert((index, kind), value);
    }

    /// Declares a mutable SSA variable for `(index, kind)` unless it is already declared as
    /// immutable.
    pub(crate) fn ensure_declared(
        &mut self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        kind: StackType,
    ) {
        if !self.immutable.contains_key(&(index, kind)) {
            let _ = self.declare(function_builder, index, kind);
        }
    }

    /// Declare one typed use of a Java local slot. Zero initialization gives
    /// Cranelift complete SSA definitions; bytecode verification determines which
    /// local reads are legal. This is not a Java initialization/liveness analysis.
    pub(crate) fn declare(
        &mut self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        kind: StackType,
    ) -> Variable {
        let ptr_type = self.ptr_type;
        *self.variables.entry((index, kind)).or_insert_with(|| {
            let machine = kind.machine_type_for(ptr_type);
            let variable = function_builder.declare_var(machine);
            let zero = match machine {
                types::F32 => function_builder.ins().f32const(0.0),
                types::F64 => function_builder.ins().f64const(0.0),
                _ => function_builder.ins().iconst(machine, 0),
            };
            function_builder.def_var(variable, zero);
            variable
        })
    }

    fn get_type(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        expected_type: impl Into<StackType>,
        index: usize,
    ) -> Result<Value> {
        let kind = expected_type.into();
        if let Some(&value) = self.immutable.get(&(index, kind)) {
            return Ok(value);
        }
        let Some(&variable) = self.variables.get(&(index, kind)) else {
            return Err(InvalidLocalVariableIndex(index));
        };
        function_builder
            .try_use_var(variable)
            .map_err(|error| InternalError(error.to_string()))
    }

    /// Get an int from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not an int.
    pub fn get_int(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
    ) -> Result<Value> {
        self.get_type(function_builder, types::I32, index)
    }

    /// Get a long from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a long.
    pub fn get_long(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
    ) -> Result<Value> {
        self.get_type(function_builder, types::I64, index)
    }

    /// Get a float from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a float.
    pub fn get_float(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
    ) -> Result<Value> {
        self.get_type(function_builder, types::F32, index)
    }

    /// Get a double from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a double.
    pub fn get_double(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
    ) -> Result<Value> {
        self.get_type(function_builder, types::F64, index)
    }

    /// Get an object reference (pointer) from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a pointer.
    pub fn get_object(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
    ) -> Result<Value> {
        self.get_type(function_builder, StackType::Reference, index)
    }

    fn set_type(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        expected_type: impl Into<StackType>,
        value: Value,
    ) -> Result<()> {
        let kind = expected_type.into();
        let value_type = function_builder.func.dfg.value_type(value);
        if value_type != kind.machine_type_for(self.ptr_type) {
            return Err(InternalError(format!(
                "Expected {kind:?}, found {value_type:?}"
            )));
        }
        let Some(&variable) = self.variables.get(&(index, kind)) else {
            return Err(InvalidLocalVariableIndex(index));
        };
        function_builder
            .try_def_var(variable, value)
            .map_err(|error| InternalError(error.to_string()))
    }

    /// Set an int in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not an int.
    pub fn set_int(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        value: Value,
    ) -> Result<()> {
        self.set_type(function_builder, index, types::I32, value)
    }

    /// Set a long in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a long.
    pub fn set_long(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        value: Value,
    ) -> Result<()> {
        self.set_type(function_builder, index, types::I64, value)
    }

    /// Set a float in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a float.
    pub fn set_float(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        value: Value,
    ) -> Result<()> {
        self.set_type(function_builder, index, types::F32, value)
    }

    /// Set a double in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a double.
    pub fn set_double(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        value: Value,
    ) -> Result<()> {
        self.set_type(function_builder, index, types::F64, value)
    }

    /// Set an object reference (pointer) in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a pointer.
    pub fn set_object(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        value: Value,
    ) -> Result<()> {
        self.set_type(function_builder, index, StackType::Reference, value)
    }

    /// Reads the SSA value of `(index, kind)` if declared in this frame.
    pub(crate) fn get_by_kind(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        kind: crate::fast::abi::FastValueKind,
    ) -> Option<Value> {
        use crate::fast::abi::FastValueKind;
        let stack_type = match kind {
            FastValueKind::Void => return None,
            FastValueKind::Int => StackType::Primitive(types::I32),
            FastValueKind::Long => StackType::Primitive(types::I64),
            FastValueKind::Float => StackType::Primitive(types::F32),
            FastValueKind::Double => StackType::Primitive(types::F64),
            FastValueKind::Object => StackType::Reference,
        };
        if let Some(&value) = self.immutable.get(&(index, stack_type)) {
            return Some(value);
        }
        let variable = *self.variables.get(&(index, stack_type))?;
        function_builder.try_use_var(variable).ok()
    }

    /// Writes `value` to `(index, kind)` in this frame.
    pub(crate) fn set_by_stack_type(
        &self,
        function_builder: &mut FunctionBuilder<'_>,
        index: usize,
        kind: StackType,
        value: Value,
    ) -> Result<()> {
        self.set_type(function_builder, index, kind, value)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::test::create_function_builder_contexts;
    use cranelift::prelude::Type;

    #[test]
    fn references_and_longs_use_distinct_ssa_variables() -> Result<()> {
        let (mut module, mut context) = create_function_builder_contexts()?;
        let mut builder = FunctionBuilder::new(&mut module.func, &mut context);
        let block = builder.create_block();
        builder.switch_to_block(block);
        let mut locals = LocalVariables::new();
        let reference = locals.declare(&mut builder, 0, StackType::Reference);
        let long = locals.declare(&mut builder, 0, types::I64.into());
        assert_ne!(reference, long);
        let object_value = builder.ins().iconst(types::I64, 0);
        let long_value = builder.ins().iconst(types::I64, 42);
        locals.set_object(&mut builder, 0, object_value)?;
        locals.set_long(&mut builder, 0, long_value)?;
        assert_eq!(locals.get_object(&mut builder, 0)?, object_value);
        assert_eq!(locals.get_long(&mut builder, 0)?, long_value);
        Ok(())
    }

    fn create_locals(
        function_builder: &mut FunctionBuilder<'_>,
        number_of_locals: usize,
        local_type: Type,
    ) -> LocalVariables {
        let mut locals = LocalVariables::new();
        for index in 0..number_of_locals {
            locals.declare(function_builder, index, local_type.into());
        }
        locals
    }

    #[test]
    fn test_get_and_set() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::I32);
        let index = 0;
        let value = function_builder.ins().iconst(types::I32, 42);
        local_variables.set_int(&mut function_builder, index, value)?;
        let result = local_variables.get_int(&mut function_builder, index)?;
        assert_eq!(result, value);
        Ok(())
    }

    #[test]
    fn test_get_error() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);

        let local_variables = LocalVariables::new();
        let result = local_variables.get_int(&mut function_builder, 0);
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn test_get_and_set_int() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::I32);
        let index = 0;
        let value = function_builder.ins().iconst(types::I32, 42);
        local_variables.set_int(&mut function_builder, index, value)?;
        let result = local_variables.get_int(&mut function_builder, index)?;
        assert_eq!(result, value);
        Ok(())
    }

    #[test]
    fn test_get_and_set_long() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::I64);
        let index = 0;
        let value = function_builder.ins().iconst(types::I64, 42);
        local_variables.set_long(&mut function_builder, index, value)?;
        let result = local_variables.get_long(&mut function_builder, index)?;
        assert_eq!(result, value);
        Ok(())
    }

    #[test]
    fn test_get_and_set_float() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::F32);
        let index = 0;
        let value = function_builder.ins().f32const(42.1);
        local_variables.set_float(&mut function_builder, index, value)?;
        let result = local_variables.get_float(&mut function_builder, index)?;
        assert_eq!(result, value);
        Ok(())
    }

    #[test]
    fn test_get_and_set_double() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::F64);
        let index = 0;
        let value = function_builder.ins().f64const(42.1);
        local_variables.set_double(&mut function_builder, index, value)?;
        let result = local_variables.get_double(&mut function_builder, index)?;
        assert_eq!(result, value);
        Ok(())
    }

    #[test]
    fn test_get_invalid() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::I32);
        let index = 0;
        let value = function_builder.ins().iconst(types::I32, 42);
        local_variables.set_int(&mut function_builder, index, value)?;
        let result = local_variables.get_long(&mut function_builder, index);
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn test_set_invalid() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut function_builder =
            FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = function_builder.create_block();
        function_builder.switch_to_block(block);
        let local_variables = create_locals(&mut function_builder, 1, types::I32);
        let index = 0;
        let value = function_builder.ins().iconst(types::I32, 42);
        local_variables.set_int(&mut function_builder, index, value)?;
        let result = local_variables.set_long(&mut function_builder, index, value);
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn test_continuation_variables_void_kind_and_undeclared_set() -> Result<()> {
        let (mut module_context, mut function_context) = create_function_builder_contexts()?;
        let mut fb = FunctionBuilder::new(&mut module_context.func, &mut function_context);
        let block = fb.create_block();
        fb.switch_to_block(block);
        let mut locals = LocalVariables::new();
        locals.declare(&mut fb, 0, StackType::Primitive(types::I32));
        locals.declare(&mut fb, 1, StackType::Reference);
        let cont_vars = locals.continuation_variables();
        assert_eq!(cont_vars.len(), 2);
        assert!(
            locals
                .get_by_kind(&mut fb, 0, crate::fast::abi::FastValueKind::Void)
                .is_none()
        );
        let val = fb.ins().iconst(types::I32, 5);
        assert!(matches!(
            locals.set_int(&mut fb, 99, val),
            Err(InvalidLocalVariableIndex(99))
        ));
        Ok(())
    }
}
