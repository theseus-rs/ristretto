use crate::Error::{InvalidConstant, InvalidConstantIndex};
use crate::Result;
use crate::Thread;
use crate::frame::ExecutionResult::Continue;
use crate::frame::{ExecutionResult, Frame, InstructionResult};
use crate::java_object::JavaObject;
use crate::operand_stack::OperandStack;
use ristretto_classfile::{Constant, attributes::Instruction};
use ristretto_classloader::{Class, Value};
use std::sync::Arc;

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc>
#[inline]
pub(crate) fn ldc(frame: &Frame, stack: &mut OperandStack, index: u8) -> Result<InstructionResult> {
    let index = u16::from(index);
    load_constant(frame, stack, index)
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc_w>
#[inline]
pub(crate) fn ldc_w(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<InstructionResult> {
    load_constant(frame, stack, index)
}

/// Load the constant at the specified index onto the stack.
/// Returns sync result for Integer/Float, async result for String, Class, or a dynamic constant.
///
/// # Errors
///
/// - `InvalidConstantIndex` if the index is out of bounds.
/// - `InvalidConstant` if the constant type is not supported.
#[expect(
    clippy::inline_always,
    reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
)]
#[inline(always)]
fn load_constant(frame: &Frame, stack: &mut OperandStack, index: u16) -> Result<InstructionResult> {
    let constant_pool = frame.constant_pool();
    let constant = constant_pool
        .get(index)
        .ok_or_else(|| InvalidConstantIndex(index))?;

    match constant {
        Constant::Integer(value) => {
            stack.push(Value::Int(*value))?;
            Ok(InstructionResult::Sync(Continue))
        }
        Constant::Float(value) => {
            stack.push(Value::Float(*value))?;
            Ok(InstructionResult::Sync(Continue))
        }
        Constant::String(_)
        | Constant::Class(_)
        | Constant::MethodType(_)
        | Constant::MethodHandle { .. } => Ok(InstructionResult::Async(Instruction::Ldc_w(index))),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } if !is_category2_dynamic(constant_pool, *name_and_type_index)? => {
            Ok(InstructionResult::Async(Instruction::Ldc_w(index)))
        }
        constant => Err(InvalidConstant {
            expected: "integer|float|string|class|method type|method handle|dynamic".to_string(),
            actual: format!("{constant:?}"),
        }),
    }
}

fn is_category2_dynamic(
    constant_pool: &ristretto_classfile::ConstantPool<'_>,
    name_and_type_index: u16,
) -> Result<bool> {
    let (_, descriptor_index) = constant_pool.try_get_name_and_type(name_and_type_index)?;
    let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
    Ok(matches!(descriptor.as_bytes(), b"J" | b"D"))
}

/// Returns `true` when `mirror` is a `java.lang.Class` mirror for `target` whose canonical
/// `java.lang.Module` (on Java 9+) is already stamped and attached, so constant-pool fast paths
/// can safely serve it without bypassing `update_cached_class_module`.
pub(crate) fn has_canonical_class_mirror(vm: &crate::VM, target: &Class, mirror: &Value) -> bool {
    if !target.is_mirror_registered() {
        return false;
    }
    if *vm.java_class_file_version() <= ristretto_classfile::JAVA_8 {
        return true;
    }
    let expected = target.canonical_module_header();
    if expected.is_null() {
        return false;
    }
    let Ok(view) = mirror.as_object_ref() else {
        return false;
    };
    let Some(mod_slot) = vm.class_module_slot(view.class()) else {
        return false;
    };
    let Ok(Value::Object(Some(current_mod))) = view.value_at_slot(mod_slot) else {
        return false;
    };
    current_mod.header_ptr() == expected
}

/// Resolve a reference or a dynamically computed constant.
pub(crate) async fn load_constant_async(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<ExecutionResult> {
    let class_file = frame.class_file_arc();
    let (value, cacheable_ldc_ref) = resolve_reference_constant_in_class_file_inner(
        &frame.thread()?,
        frame.class(),
        &class_file,
        index,
    )
    .await?;
    if cacheable_ldc_ref
        && let Value::Object(Some(obj)) = &value
        && Arc::ptr_eq(&class_file, &frame.class().current_class_file())
        && let Ok(entries) = frame.alloc_refs()
        && !entries.is_invalidated()
        && let Some(entry) = entries.get(index)
        && entry.ldc_ref().is_none()
    {
        entry.set_ldc_ref(ristretto_classloader::GcObjectWeak::new(
            obj,
            ristretto_gc::ReferenceKind::Weak,
        ));
    }
    stack.push(value)?;
    Ok(Continue)
}

/// Resolve a reference constant without initializing its target class. Both
/// interpreter and generated requests retain the returned owning value.
pub(crate) async fn resolve_reference_constant(
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    index: u16,
) -> Result<Value> {
    let cf = class.current_class_file();
    resolve_reference_constant_in_class_file(thread, class, &cf, index).await
}

/// Resolve a reference constant from an explicit `ClassFile` (EMCP-safe across redefinition).
pub(crate) async fn resolve_reference_constant_in_class_file(
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    index: u16,
) -> Result<Value> {
    resolve_reference_constant_in_class_file_inner(thread, class, class_file, index)
        .await
        .map(|(value, _)| value)
}

#[expect(
    clippy::too_many_lines,
    reason = "Handles all constant pool reference variants inline for clarity"
)]
async fn resolve_reference_constant_in_class_file_inner(
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    class_file: &Arc<ristretto_classfile::ClassFile<'static>>,
    index: u16,
) -> Result<(Value, bool)> {
    let has_patches = class.has_constant_pool_patches();
    if has_patches && let Some(patched) = class.constant_pool_patch(index)? {
        return Ok((patched, false));
    }

    let constant_pool = &class_file.constant_pool;
    let constant = constant_pool
        .get(index)
        .ok_or_else(|| InvalidConstantIndex(index))?;

    match constant {
        Constant::String(utf8_index) => {
            let vm = thread.vm()?;
            if !has_patches
                && let Some(table) = vm
                    .resolved_constants
                    .try_for_class_file(class, Some(class_file))
                && let Some(entry) = table.get(index)
                && let Some(cached) = entry.get()
                && let Ok(val) = cached.as_ref()
                && let Some(value) = val.to_value()
            {
                return Ok((value, true));
            }
            let utf8_value = constant_pool.try_get_utf8(*utf8_index)?;
            let string_pool = vm.string_pool();
            let value = string_pool.intern_java_str(thread, utf8_value).await?;
            if !has_patches {
                let table = vm
                    .resolved_constants
                    .for_class_file(class, Some(class_file));
                if let Some(entry) = table.get(index) {
                    let _ = entry.get_or_init(|| {
                        Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                            class.is_unloadable(),
                            value.clone(),
                        )))
                    });
                }
            }
            Ok((value, !has_patches))
        }
        Constant::Class(class_index) => {
            let vm = thread.vm()?;
            let cacheable = !has_patches && !vm.is_initializing();
            if cacheable
                && let Some(table) = vm
                    .resolved_constants
                    .try_for_class_file(class, Some(class_file))
                && let Some(entry) = table.get(index)
                && let Some(cached) = entry.get()
                && let Ok(val) = cached.as_ref()
                && let Some(value) = val.to_value()
            {
                return Ok((value, true));
            }
            let class_name = constant_pool.try_get_utf8(*class_index)?;
            let target = super::resolve_symbolic_class(thread, class, class_name).await?;
            let value = target.to_object(thread).await?;
            let mirror_cacheable = cacheable && has_canonical_class_mirror(&vm, &target, &value);
            if mirror_cacheable {
                let table = vm
                    .resolved_constants
                    .for_class_file(class, Some(class_file));
                if let Some(entry) = table.get(index) {
                    let _ = entry.get_or_init(|| {
                        Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                            class.is_unloadable(),
                            value.clone(),
                        )))
                    });
                }
            }
            Ok((value, mirror_cacheable))
        }
        Constant::MethodType(descriptor_index) => {
            let descriptor = constant_pool.try_get_utf8(*descriptor_index)?;
            let descriptor = descriptor.to_str_lossy();
            Ok((
                super::get_method_type(thread, class, &descriptor).await?,
                false,
            ))
        }
        Constant::MethodHandle { .. } => Ok((
            super::resolve_method_handle_in_class_file(thread, class, class_file, index).await?,
            false,
        )),
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let value = super::resolve_dynamic_constant_in_class_file(
                thread,
                class,
                class_file,
                index,
                &[],
            )
            .await?;
            let (_, descriptor) = constant_pool.try_get_name_and_type(*name_and_type_index)?;
            if constant_pool.try_get_utf8(*descriptor)?.len() == 1 {
                Ok((value.as_object_ref()?.value("value")?, false))
            } else {
                Ok((value, false))
            }
        }
        _ => Err(InvalidConstantIndex(index)),
    }
}

/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc2_w>
#[expect(
    clippy::inline_always,
    reason = "Merge the synchronous fast path into dispatch to avoid per-instruction result copies"
)]
#[inline(always)]
pub(crate) fn ldc2_w(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<InstructionResult> {
    let constant_pool = frame.constant_pool();
    let constant = constant_pool
        .get(index)
        .ok_or_else(|| InvalidConstantIndex(index))?;

    let value = match constant {
        Constant::Dynamic {
            name_and_type_index,
            ..
        } if is_category2_dynamic(constant_pool, *name_and_type_index)? => {
            return Ok(InstructionResult::Async(Instruction::Ldc_w(index)));
        }
        Constant::Long(value) => Value::Long(*value),
        Constant::Double(value) => Value::Double(*value),
        constant => {
            return Err(InvalidConstant {
                expected: "long|double|dynamic".to_string(),
                actual: format!("{constant:?}"),
            });
        }
    };
    stack.push(value)?;
    Ok(InstructionResult::Sync(Continue))
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::frame::ExecutionResult;
    use std::sync::Arc;

    /// Helper to resolve `InstructionResult` into `ExecutionResult` for tests.
    async fn resolve_instruction_result(
        result: Result<InstructionResult>,
        frame: &Frame,
        stack: &mut OperandStack,
    ) -> Result<ExecutionResult> {
        match result? {
            InstructionResult::Sync(exec_result) => Ok(exec_result),
            InstructionResult::Async(instruction) => frame.process_async(stack, &instruction).await,
        }
    }

    #[tokio::test]
    async fn test_ldc() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let index = u8::try_from(index)?;
        let process_result =
            resolve_instruction_result(ldc(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc_w() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let process_result =
            resolve_instruction_result(ldc_w(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_constant_integer() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        assert_eq!(42, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_float() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_float(42.1)?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_string() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_string("foo")?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        let object = stack.pop_object()?.expect("object");
        let guard = object.as_reference()?;
        assert_eq!("String(\"foo\")", format!("{guard}"));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_class() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_class("java/lang/Object")?;
        let process_result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await?;
        assert_eq!(process_result, Continue);
        let object = stack.pop_object()?.expect("object");
        let guard = object.as_reference()?;
        assert_eq!("Class(java.lang.Object)", format!("{guard}"));
        Ok(())
    }

    #[tokio::test]
    async fn test_missing_class_constant_is_linkage_error() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let pool = Arc::get_mut(frame.class_mut())
            .expect("class")
            .constant_pool_mut();
        let index = pool.add_class("MissingLdcTarget")?;
        let mut stack = OperandStack::with_max_size(1);
        let error = load_constant_async(&frame, &mut stack, index).await;
        match error {
            Err(crate::Error::JavaError(crate::JavaError::NoClassDefFoundError(name))) => {
                assert_eq!(name, "MissingLdcTarget");
            }
            Err(crate::Error::Throwable(throwable)) => {
                let object = throwable.as_object_ref()?;
                assert_eq!(object.class().name(), "java/lang/NoClassDefFoundError");
                assert_eq!(
                    object.value("detailMessage")?.as_string()?,
                    "MissingLdcTarget"
                );
            }
            other => panic!("expected NoClassDefFoundError, got {other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_invalid_index() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let result =
            resolve_instruction_result(load_constant(&frame, stack, 42), &frame, stack).await;
        assert!(matches!(result, Err(InvalidConstantIndex(42))));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_invalid_type() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_long(42)?;
        let result =
            resolve_instruction_result(load_constant(&frame, stack, index), &frame, stack).await;
        assert!(matches!(
            result,
            Err(InvalidConstant {
                expected,
                actual
            }) if expected == "integer|float|string|class|method type|method handle|dynamic"
                && actual == "Long(42)"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_long() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_long(42)?;
        ldc2_w(&frame, stack, index)?;
        assert_eq!(42, stack.pop_long()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_double() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_double(42.1)?;
        ldc2_w(&frame, stack, index)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_invalid_index() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let result = ldc2_w(&frame, stack, 42);
        assert!(matches!(result, Err(InvalidConstantIndex(42))));
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_invalid_type() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let index = constant_pool.add_integer(42)?;
        let result = ldc2_w(&frame, stack, index);
        assert!(matches!(
            result,
            Err(InvalidConstant {
                expected,
                actual
            }) if expected == "long|double|dynamic" && actual == "Integer(42)"
        ));

        Ok(())
    }

    #[tokio::test]
    async fn test_load_constant_rejects_category2_dynamic() -> Result<()> {
        for descriptor in ["J", "D"] {
            let (_vm, _thread, mut frame) = crate::test::frame().await?;
            let stack = &mut OperandStack::with_max_size(1);
            let class = frame.class_mut();
            let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
            let index = constant_pool.add_dynamic(0, "wide", descriptor)?;
            let result = load_constant(&frame, stack, index);
            assert!(
                matches!(result, Err(InvalidConstant { .. })),
                "ldc accepted category-2 dynamic constant {descriptor}: {result:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ldc2_w_rejects_category1_dynamic() -> Result<()> {
        for descriptor in ["I", "F", "Ljava/lang/String;"] {
            let (_vm, _thread, mut frame) = crate::test::frame().await?;
            let stack = &mut OperandStack::with_max_size(1);
            let class = frame.class_mut();
            let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
            let index = constant_pool.add_dynamic(0, "narrow", descriptor)?;
            let result = ldc2_w(&frame, stack, index);
            assert!(
                matches!(result, Err(InvalidConstant { .. })),
                "ldc2_w accepted category-1 dynamic constant {descriptor}: {result:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies ldc Constant::Class caching during VM init, pre-canonical stub module, and post-boot canonical upgrade through reg_vm"
    )]
    async fn test_ldc_class_does_not_cache_during_initializing_or_before_canonical_module()
    -> Result<()> {
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
            attributes::Attribute,
        };
        use ristretto_classloader::Object;

        struct InitGuard<'a>(&'a crate::VM);
        impl Drop for InitGuard<'_> {
            fn drop(&mut self) {
                self.0.set_initializing(false);
            }
        }

        fn same_ref(a: &Value, b: &Value) -> bool {
            match (a, b) {
                (Value::Object(Some(x)), Value::Object(Some(y))) => x.ptr_eq(y),
                (Value::Object(None), Value::Object(None)) => true,
                _ => false,
            }
        }

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let object_class = thread.class("java/lang/Object").await?;

        // 1. Define a bootstrap-style target class with a pre-boot placeholder Module stub
        //    (`layer == null`, `descriptor == null`).
        let mut target_cp = ConstantPool::default();
        let target_this = target_cp.add_class("test/ldc/BootModuleTarget")?;
        let target_super = target_cp.add_class("java/lang/Object")?;
        let target = Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: target_cp,
                this_class: target_this,
                super_class: target_super,
                ..Default::default()
            },
        )?;
        target.set_parent(Some(object_class.clone()))?;
        target.set_module_name(Some("test.ldc.mod".to_string()))?;
        thread.register_class(target.clone()).await?;

        let module_class = thread.class("java/lang/Module").await?;
        let mut stub_obj = Object::new_in_async(gc, module_class.clone()).await?;
        stub_obj.set_value_unchecked("name", "test.ldc.mod".to_object(&thread).await?)?;
        let stub_module = Value::try_from_object_async(gc, stub_obj).await?;
        let mut stub_defined = crate::DefinedModule::new("test.ldc.mod".to_string(), false);
        stub_defined.packages.insert("test.ldc".to_string());
        stub_defined.module_object = Some(stub_module.clone());
        vm.module_system().define_module(stub_defined);

        // 2. Define a caller class whose methods execute `ldc_w` on both `Object.class` and
        //    `BootModuleTarget.class` through `reg_vm` (`RegOp::Ldc` + `load_constant_async`).
        let mut caller_cp = ConstantPool::default();
        let caller_this = caller_cp.add_class("test/ldc/BootModuleCaller")?;
        let caller_super = caller_cp.add_class("java/lang/Object")?;
        let target_cp_idx = caller_cp.add_class("test/ldc/BootModuleTarget")?;
        let code_idx = caller_cp.add_utf8("Code")?;
        let m_desc = caller_cp.add_utf8("()Ljava/lang/Class;")?;
        let get_obj_name = caller_cp.add_utf8("getObj")?;
        let get_target_name = caller_cp.add_utf8("getTarget")?;
        let caller = Class::from(
            None,
            ClassFile {
                version: Version::Java21 { minor: 0 },
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: caller_cp,
                this_class: caller_this,
                super_class: caller_super,
                methods: vec![
                    Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: get_obj_name,
                        descriptor_index: m_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_idx,
                            max_stack: 1,
                            max_locals: 0,
                            code: vec![Instruction::Ldc_w(caller_super), Instruction::Areturn],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                    Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: get_target_name,
                        descriptor_index: m_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_idx,
                            max_stack: 1,
                            max_locals: 0,
                            code: vec![Instruction::Ldc_w(target_cp_idx), Instruction::Areturn],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    },
                ],
                ..Default::default()
            },
        )?;
        caller.set_parent(Some(object_class.clone()))?;
        caller.set_module_name(Some("test.ldc.mod".to_string()))?;
        thread.register_class(caller.clone()).await?;
        thread.initialize_class(&caller).await?;

        let get_obj = caller.try_get_method("getObj", "()Ljava/lang/Class;")?;
        let get_target = caller.try_get_method("getTarget", "()Ljava/lang/Class;")?;
        let no_args: &[Value] = &[];

        // Ensure `java/lang/Object` already has its canonical module stamped before simulating init.
        let _ = object_class.to_object(&thread).await?;
        let _ = object_class.to_object(&thread).await?;
        assert!(!object_class.canonical_module_header().is_null());

        // 3. While `vm.is_initializing()` is true, neither `alloc_refs.ldc_ref` nor
        //    `resolved_constants` may cache any `Constant::Class` entry.
        {
            vm.set_initializing(true);
            let _guard = InitGuard(&vm);

            let obj_mirror = thread
                .execute(&caller, &get_obj, no_args)
                .await?
                .expect("Object.class");
            assert!(!obj_mirror.is_null());

            let target_mirror = thread
                .execute(&caller, &get_target, no_args)
                .await?
                .expect("BootModuleTarget.class");
            assert!(same_ref(
                &target_mirror.as_object_ref()?.value("module")?,
                &stub_module
            ));

            let alloc_refs = vm.alloc_ref_cache().for_class(&caller);
            assert!(
                alloc_refs
                    .get(caller_super)
                    .and_then(|e| e.ldc_ref())
                    .is_none(),
                "alloc_refs.ldc_ref must not cache Constant::Class while vm.is_initializing()"
            );
            assert!(
                alloc_refs
                    .get(target_cp_idx)
                    .and_then(|e| e.ldc_ref())
                    .is_none(),
                "alloc_refs.ldc_ref must not cache pre-boot Constant::Class while vm.is_initializing()"
            );
            assert!(
                vm.resolved_constants
                    .try_for_class_file(&caller, None)
                    .is_none_or(|t| t
                        .get(caller_super)
                        .and_then(std::sync::OnceLock::get)
                        .is_none()),
                "resolved_constants must not cache Constant::Class while vm.is_initializing()"
            );
            assert!(
                vm.resolved_constants
                    .try_for_class_file(&caller, None)
                    .is_none_or(|t| t
                        .get(target_cp_idx)
                        .and_then(std::sync::OnceLock::get)
                        .is_none()),
                "resolved_constants must not cache pre-boot Constant::Class while vm.is_initializing()"
            );
        }

        // 4. Even after `vm.is_initializing()` becomes false, a target whose mirror only has a
        //    pre-boot stub Module (missing `layer`/`descriptor`) must not be cached in
        //    `alloc_refs.ldc_ref` or `resolved_constants`.
        let stub_mirror = thread
            .execute(&caller, &get_target, no_args)
            .await?
            .expect("BootModuleTarget.class with stub");
        assert!(same_ref(
            &stub_mirror.as_object_ref()?.value("module")?,
            &stub_module
        ));
        assert!(target.canonical_module_header().is_null());
        let alloc_refs = vm.alloc_ref_cache().for_class(&caller);
        assert!(
            alloc_refs
                .get(target_cp_idx)
                .and_then(|e| e.ldc_ref())
                .is_none(),
            "alloc_refs.ldc_ref must not cache Constant::Class before canonical module is stamped"
        );
        assert!(
            vm.resolved_constants
                .try_for_class_file(&caller, None)
                .is_none_or(|t| t
                    .get(target_cp_idx)
                    .and_then(std::sync::OnceLock::get)
                    .is_none()),
            "resolved_constants must not cache Constant::Class before canonical module is stamped"
        );

        // 5. Once the real canonical Module (`layer != null && descriptor != null`) is defined,
        //    `RegOp::Ldc` must NOT serve a stale pre-boot mirror; it must upgrade the mirror to
        //    the canonical Module and then populate `alloc_refs.ldc_ref`.
        let boot_layer = thread
            .try_invoke(
                "java.lang.ModuleLayer",
                "boot()Ljava/lang/ModuleLayer;",
                no_args,
            )
            .await?;
        let base_mod = vm
            .module_system()
            .get_module("java.base")
            .and_then(|m| m.module_object)
            .expect("java.base module");
        let base_desc = base_mod.as_object_ref()?.value("descriptor")?;

        let mut real_obj = Object::new_in_async(gc, module_class).await?;
        real_obj.set_value_unchecked("name", "test.ldc.mod".to_object(&thread).await?)?;
        real_obj.set_value_unchecked("layer", boot_layer)?;
        real_obj.set_value_unchecked("descriptor", base_desc)?;
        let real_module = Value::try_from_object_async(gc, real_obj).await?;

        let mut real_defined = crate::DefinedModule::new("test.ldc.mod".to_string(), false);
        real_defined.packages.insert("test.ldc".to_string());
        real_defined.module_object = Some(real_module.clone());
        vm.module_system().define_module(real_defined);

        let upgraded = thread
            .execute(&caller, &get_target, no_args)
            .await?
            .expect("upgraded BootModuleTarget.class");
        assert!(same_ref(&stub_mirror, &upgraded));
        assert!(
            same_ref(&upgraded.as_object_ref()?.value("module")?, &real_module),
            "RegOp::Ldc must upgrade cached mirror to canonical Module after boot"
        );
        let Value::Object(Some(real_gc)) = &real_module else {
            panic!("real_module should be an object");
        };
        assert_eq!(target.canonical_module_header(), real_gc.header_ptr());
        assert!(
            alloc_refs
                .get(target_cp_idx)
                .and_then(|e| e.ldc_ref())
                .is_some(),
            "post-boot canonical Constant::Class mirror should now be cached in alloc_refs.ldc_ref"
        );

        // Subsequent execution hits the fast path and returns the upgraded mirror.
        let fast = thread
            .execute(&caller, &get_target, no_args)
            .await?
            .expect("fast-path BootModuleTarget.class");
        assert!(same_ref(&upgraded, &fast));
        assert!(same_ref(
            &fast.as_object_ref()?.value("module")?,
            &real_module
        ));
        assert!(same_ref(&Value::Object(None), &Value::Object(None)));
        assert!(!same_ref(&Value::Object(None), &fast));
        Ok(())
    }

    #[tokio::test]
    async fn test_resolve_reference_constant_method_type_handle_and_invalid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut cp = ristretto_classfile::ConstantPool::default();
        let this_cls = cp.add_class("LdcRefConstTest")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let str_idx = cp.add_string("ldc-ref-str")?;
        let mt_idx = cp.add_method_type("(I)I")?;
        let mref_idx = cp.add_method_ref(super_cls, "hashCode", "()I")?;
        let handle_idx =
            cp.add_method_handle(ristretto_classfile::ReferenceKind::InvokeVirtual, mref_idx)?;
        let cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: cp,
                this_class: this_cls,
                super_class: super_cls,
                ..Default::default()
            },
        )?;

        let s_val = resolve_reference_constant(&thread, &cls, str_idx).await?;
        assert!(!s_val.is_null());
        let mt_val = resolve_reference_constant(&thread, &cls, mt_idx).await?;
        assert!(!mt_val.is_null());
        let handle_val = resolve_reference_constant(&thread, &cls, handle_idx).await?;
        assert!(!handle_val.is_null());
        assert!(
            resolve_reference_constant(&thread, &cls, 999)
                .await
                .is_err()
        );
        assert!(
            resolve_reference_constant(&thread, &cls, mref_idx)
                .await
                .is_err()
        );
        Ok(())
    }
}
