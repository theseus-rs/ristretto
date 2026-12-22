use crate::Error::{InternalError, InvalidStackValue};
use crate::JavaError::{
    ArrayIndexOutOfBoundsException, ArrayStoreException, ClassCastException, InstantiationError,
    NullPointerException,
};
use crate::flat_fast;
use crate::frame::ExecutionResult::Return;
use crate::frame::{ExecutionResult, ExecutionResult::Continue, Frame};
use crate::local_variables::{FrameValue, LocalVariables};
use crate::operand_stack::OperandStack;
use crate::thread::Thread;
use crate::{Result, Value};
use ristretto_classfile::ClassAccessFlags;
use ristretto_classloader::{Class, FastArrayAccess, FlatReference, GcObject};
use ristretto_gc::HeapRef;
use ristretto_types::Assignable;
use std::sync::Arc;

/// # References
///
/// - [JVMS §6.5.aconst_null](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aconst_null)
#[inline]
pub(crate) fn aconst_null(stack: &mut OperandStack) -> Result<()> {
    stack.push_heap_ref(HeapRef::NULL)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.aload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload)
#[inline]
pub(crate) fn aload(locals: &LocalVariables, stack: &mut OperandStack, index: u8) -> Result<()> {
    let href = locals.get_heap_ref(usize::from(index))?;
    stack.push_heap_ref(href)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.aload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn aload_w(locals: &LocalVariables, stack: &mut OperandStack, index: u16) -> Result<()> {
    let href = locals.get_heap_ref(usize::from(index))?;
    stack.push_heap_ref(href)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
#[inline]
pub(crate) fn aload_0(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let href = locals.get_heap_ref(0)?;
    stack.push_heap_ref(href)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
#[inline]
pub(crate) fn aload_1(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let href = locals.get_heap_ref(1)?;
    stack.push_heap_ref(href)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
#[inline]
pub(crate) fn aload_2(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let href = locals.get_heap_ref(2)?;
    stack.push_heap_ref(href)?;
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
#[inline]
pub(crate) fn aload_3(locals: &LocalVariables, stack: &mut OperandStack) -> Result<()> {
    let href = locals.get_heap_ref(3)?;
    stack.push_heap_ref(href)?;
    Ok(())
}

/// Legacy jsr return addresses use integer storage; verification restricts their use to astore/ret.
#[inline]
fn store_reference_or_return_address(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: usize,
) -> Result<()> {
    let value = stack.pop_frame_value()?;
    match value {
        FrameValue::Object(_) | FrameValue::Int(_) => locals.set_frame_value(index, value)?,
        value => {
            return Err(InvalidStackValue {
                expected: "reference or returnAddress".to_string(),
                actual: value.format_for_error(stack.collector(), None),
            });
        }
    }
    Ok(())
}

/// # References
///
/// - [JVMS §6.5.astore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore)
#[inline]
pub(crate) fn astore(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u8,
) -> Result<()> {
    store_reference_or_return_address(locals, stack, usize::from(index))
}

/// # References
///
/// - [JVMS §6.5.astore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore)
/// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
#[inline]
pub(crate) fn astore_w(
    locals: &mut LocalVariables,
    stack: &mut OperandStack,
    index: u16,
) -> Result<()> {
    store_reference_or_return_address(locals, stack, usize::from(index))
}

/// # References
///
/// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
#[inline]
pub(crate) fn astore_0(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    store_reference_or_return_address(locals, stack, 0)
}

/// # References
///
/// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
#[inline]
pub(crate) fn astore_1(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    store_reference_or_return_address(locals, stack, 1)
}

/// # References
///
/// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
#[inline]
pub(crate) fn astore_2(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    store_reference_or_return_address(locals, stack, 2)
}

/// # References
///
/// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
#[inline]
pub(crate) fn astore_3(locals: &mut LocalVariables, stack: &mut OperandStack) -> Result<()> {
    store_reference_or_return_address(locals, stack, 3)
}

/// # References
///
/// - [JVMS §6.5.aaload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aaload)
#[inline]
pub(crate) fn aaload(stack: &mut OperandStack) -> Result<()> {
    let index = stack.pop_int()?;
    let href = stack.pop_heap_ref()?;
    if href.is_null() {
        return Err(NullPointerException(None).into());
    }
    let Some(gc) = stack.collector() else {
        return Err(NullPointerException(None).into());
    };
    match flat_fast::read_ref_elem(gc, href, index) {
        FastArrayAccess::Ok(elem) => {
            stack.push_heap_ref(elem)?;
            Ok(())
        }
        FastArrayAccess::OutOfBounds { index, length } => {
            Err(ArrayIndexOutOfBoundsException { index, length }.into())
        }
        FastArrayAccess::WrongType => {
            let actual = GcObject::from_heap_ref_rooted(gc, href)
                .map_or_else(|| "<managed>".to_owned(), |o| o.to_string());
            Err(InvalidStackValue {
                expected: "reference array".to_string(),
                actual,
            })
        }
    }
}

/// Synchronous fast path for `aastore`.
///
/// # References
///
/// - [JVMS §6.5.aastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aastore)
#[inline]
pub(crate) async fn aastore(frame: &Frame, stack: &mut OperandStack) -> Result<ExecutionResult> {
    let value = stack.pop_object()?;
    let index = stack.pop_int()?;
    let Some(reference) = stack.pop_object()? else {
        return Err(NullPointerException(None).into());
    };
    let thread = frame.thread()?;
    store_reference_array(&thread, &reference, index, value).await?;
    Ok(Continue)
}

/// Checked reference-array publication shared by interpreter and compiled helpers.
/// Array/value owners outlive every await; payload guards never cross resolution.
pub(crate) async fn store_reference_array(
    thread: &Thread,
    reference: &GcObject,
    index: i32,
    value: Option<GcObject>,
) -> Result<()> {
    let (class, slot, length) = {
        let guard = reference.as_reference()?;
        let FlatReference::Array(array) = &guard else {
            return Err(InvalidStackValue {
                expected: "reference array".to_owned(),
                actual: guard.to_string(),
            });
        };
        let length = array.len();
        let slot = reference_array_index(index, length)?;
        (array.class.clone(), slot, length)
    };
    if let Some(value) = &value {
        // Resolve the actual component definition, including hidden/sibling-loader
        // classes. A type test must not initialize either component or value class.
        let component = thread.array_component_class(&class).await?;
        if !is_instance_of(thread, value, &component).await? {
            let value_class_name = value.class_name()?.replace('/', ".");
            return Err(ArrayStoreException(value_class_name).into());
        }
    }
    let mut guard = reference.as_reference_mut()?;
    guard
        .set_array_element(slot, Value::Object(value))
        .map_err(|_| ArrayIndexOutOfBoundsException { index, length })?;
    Ok(())
}

fn reference_array_index(index: i32, length: usize) -> Result<usize> {
    usize::try_from(index)
        .ok()
        .filter(|index| *index < length)
        .ok_or_else(|| ArrayIndexOutOfBoundsException { index, length }.into())
}

/// # References
///
/// - [JVMS §6.5.areturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.areturn)
#[inline]
pub(crate) fn areturn(stack: &mut OperandStack) -> Result<ExecutionResult> {
    let value = stack.pop_object()?;
    Ok(Return(Some(Value::Object(value))))
}

/// Creates a new object of the specified class type.
///
/// # References
///
/// - [JVMS §6.5.new](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.new)
///
/// # Instance Field Initialization (JLS §12.5)
///
/// This instruction performs the **allocation phase** of object creation:
///
/// 1. **Class initialization**: The class is initialized if not already (triggers `<clinit>`)
/// 2. **Memory allocation**: Space is allocated for all instance fields in the class hierarchy
/// 3. **Zero initialization**: All fields are set to default zero values (0, 0.0, false, null)
///
/// **This does NOT execute any constructor (`<init>`).**
///
/// The constructor invocation is handled separately by a subsequent `invokespecial` instruction
/// targeting an `<init>` method.
///
/// # JVM Behavior
///
/// ```text
/// new <class>           ; Allocates object, zeroes all fields, pushes reference
/// dup                   ; Duplicate reference (for consuming by invokespecial)
/// invokespecial <init>  ; Calls constructor, which initializes fields
/// ```
///
/// # Instance Fields vs Static Fields
///
/// - **Static fields**: Already initialized during class initialization (triggered by this instruction)
/// - **Instance fields**: Zeroed here, then initialized by constructor (`<init>`)
#[inline]
pub(crate) async fn new(
    frame: &Frame,
    stack: &mut OperandStack,
    index: u16,
) -> Result<ExecutionResult> {
    let thread = frame.thread()?;
    let class = frame.allocation_class(&thread, index).await?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    // Populate per-class constant-pool allocation cache once the class is initialized so
    // subsequent `new` instructions allocate synchronously via TLAB bump pointer.
    if matches!(class.is_initialized(), Ok(true))
        && let Ok(entries) = frame.alloc_refs()
        && !entries.is_invalidated()
        && let Some(entry) = entries.get(index)
        && entry.instance().is_none()
        && let (Ok(type_id), Ok(layout)) = (class.gc_type_id(gc), class.instance_layout())
    {
        let size = layout.instance_size as usize;
        let extra_flags = if layout.reference_kind.is_some() {
            ristretto_gc::IS_REFERENCE_BIT
        } else {
            0
        };
        entry.set_instance((type_id, size, extra_flags, class.clone()));
    }
    // Allocate object with all instance fields zeroed (does NOT call constructor)
    let object = GcObject::try_new_instance_async(gc, &class).await?;
    stack.push(Value::Object(Some(object)))?;
    Ok(Continue)
}

/// Check the resolved target before `new` can run its class initializer (JVMS §6.5).
pub(crate) fn check_new_target(class: &Class) -> Result<()> {
    if class
        .class_file()
        .access_flags
        .intersects(ClassAccessFlags::ABSTRACT | ClassAccessFlags::INTERFACE)
    {
        return Err(InstantiationError(class.name().replace('/', ".")).into());
    }
    Ok(())
}

pub(crate) fn cache_type_check_entry(
    entry: &flat_fast::AllocRefEntry,
    target: &Arc<Class>,
    gc: &ristretto_gc::GarbageCollector,
) {
    if entry.type_check().is_some() {
        return;
    }
    let cached = if target.name() == "java/lang/Object" {
        Some(flat_fast::CachedTypeCheck::AnyObject)
    } else if target.is_array()
        && matches!(
            target.name(),
            "[Z" | "[B" | "[C" | "[S" | "[I" | "[J" | "[F" | "[D"
        )
    {
        target
            .gc_type_id(gc)
            .ok()
            .map(flat_fast::CachedTypeCheck::PrimitiveArray)
    } else if !target.is_interface()
        && !target
            .class_file()
            .access_flags
            .contains(ClassAccessFlags::ABSTRACT)
    {
        target
            .gc_type_id(gc)
            .ok()
            .map(|type_id| flat_fast::CachedTypeCheck::ExactClass {
                type_id,
                is_final_non_array: !target.is_array()
                    && target
                        .class_file()
                        .access_flags
                        .contains(ClassAccessFlags::FINAL),
                target: (!target.is_array()).then(|| target.clone()),
            })
    } else if !target.is_array() {
        Some(flat_fast::CachedTypeCheck::Hierarchy(target.clone()))
    } else {
        None
    };
    if let Some(cached) = cached {
        entry.set_type_check(cached);
    }
}

fn cache_type_check(
    frame: &Frame,
    class_index: u16,
    target: &Arc<Class>,
    gc: &ristretto_gc::GarbageCollector,
) {
    let Ok(entries) = frame.alloc_refs() else {
        return;
    };
    if entries.is_invalidated() {
        return;
    }
    let Some(entry) = entries.get(class_index) else {
        return;
    };
    cache_type_check_entry(entry, target, gc);
}

/// # References
///
/// - [JVMS §6.5.checkcast](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.checkcast)
#[inline]
pub(crate) async fn checkcast(
    frame: &Frame,
    stack: &OperandStack,
    class_index: u16,
) -> Result<ExecutionResult> {
    let Value::Object(object) = stack.peek()? else {
        return Err(InternalError("Expected object".to_string()));
    };
    let Some(object) = object else {
        return Ok(Continue);
    };

    let constant_pool = frame.constant_pool();
    let class_name = constant_pool.try_get_class(class_index)?;
    let thread = frame.thread()?;
    let class = super::resolve_symbolic_class(&thread, frame.class(), class_name).await?;
    if let Ok(vm) = thread.vm() {
        cache_type_check(frame, class_index, &class, vm.garbage_collector());
    }
    if !is_instance_of(&thread, &object, &class).await? {
        let source_class_name = object.class_name()?.replace('/', ".");
        let target_class_name = class_name.to_rust_string().replace('/', ".");
        return Err(ClassCastException {
            source_class_name,
            target_class_name,
        }
        .into());
    }
    Ok(Continue)
}

/// Returns `true` when `instanceof <class_name>` can safely short-circuit to `false` without
/// eagerly loading an unloaded same-package JDK bootstrap class (e.g. `java/lang/VirtualThread`
/// or `java/util/HashMap$TreeNode`). Because every superclass and interface of a live class
/// instance or linked reference array is already loaded, an unloaded class cannot be a supertype
/// of `object` — except for primitive arrays, which are allocated directly with fixed GC type IDs
/// without loading `[T`, `java/lang/Cloneable`, or `java/io/Serializable`.
async fn can_short_circuit_unloaded_instanceof(
    frame: &Frame,
    thread: &Thread,
    object: &GcObject,
    class_name: &ristretto_classfile::JavaStr,
) -> bool {
    if object.is_primitive_array()
        || class_name.as_bytes().starts_with(b"[")
        || matches!(
            class_name.as_bytes(),
            b"java/lang/Cloneable" | b"java/io/Serializable"
        )
    {
        return false;
    }
    let caller = frame.class();
    if caller.is_hidden() {
        return false;
    }
    let caller_name = caller.name();
    if !(caller_name.starts_with("java/")
        || caller_name.starts_with("jdk/")
        || caller_name.starts_with("sun/"))
    {
        return false;
    }
    let Ok(Some(loader)) = caller.class_loader() else {
        return false;
    };
    if loader.loader_type() != Some(ristretto_classloader::ClassLoaderType::Bootstrap) {
        return false;
    }
    let Ok(vm) = thread.vm() else {
        return false;
    };
    if vm.jvmti_manager().has_class_events()
        || !vm.configuration().java_agents().is_empty()
        || vm
            .configuration()
            .bootstrap_class_path()
            .iter()
            .next()
            .is_some()
        || !vm.configuration().patch_modules().is_empty()
        || ristretto_types::InstrumentationManager::try_for_vm(&*vm)
            .is_some_and(|mgr| mgr.has_active_transformers())
    {
        return false;
    }
    let caller_pkg = caller_name.rsplit_once('/').map_or("", |(p, _)| p);
    let target_str = class_name.to_str_lossy();
    let target_pkg = target_str.rsplit_once('/').map_or("", |(p, _)| p);
    caller_pkg == target_pkg && loader.find_loaded_local(class_name).await.is_none()
}

/// # References
///
/// - [JVMS §6.5.instanceof](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.instanceof)
#[inline]
pub(crate) async fn instanceof(
    frame: &Frame,
    stack: &mut OperandStack,
    class_index: u16,
) -> Result<ExecutionResult> {
    let object = stack.pop_object()?;
    let Some(object) = object else {
        stack.push_int(0)?;
        return Ok(Continue);
    };

    let constant_pool = frame.constant_pool();
    let class_name = constant_pool.try_get_class(class_index)?;
    let thread = frame.thread()?;
    if can_short_circuit_unloaded_instanceof(frame, &thread, &object, class_name).await {
        stack.push_int(0)?;
        return Ok(Continue);
    }
    let class = super::resolve_symbolic_class(&thread, frame.class(), class_name).await?;
    if let Ok(vm) = thread.vm() {
        cache_type_check(frame, class_index, &class, vm.garbage_collector());
    }
    if is_instance_of(&thread, &object, &class).await? {
        stack.push_int(1)?;
    } else {
        stack.push_int(0)?;
    }
    Ok(Continue)
}

#[inline]
pub(crate) async fn is_instance_of(
    thread: &Thread,
    object: &GcObject,
    class: &Arc<Class>,
) -> Result<bool> {
    let object_class = if let Ok(resolved) = object.object_class() {
        resolved
    } else {
        let name = object.class_name()?;
        thread.class(&name).await?
    };

    class.is_assignable_from(thread, &object_class).await
}

#[cfg(test)]
#[path = "reference_store_tests.rs"]
mod reference_store_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error::{InvalidOperand, JavaError};
    use crate::JavaError::NullPointerException;
    use crate::java_object::JavaObject;
    use ristretto_classloader::{Object, Reference};
    use std::sync::Arc;

    #[test]
    fn test_aconst_null() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        aconst_null(stack)?;
        assert_eq!(Value::Object(None), stack.pop()?);
        Ok(())
    }

    #[test]
    fn test_aload() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_object(0, None)?;
        let stack = &mut OperandStack::with_max_size(1);
        aload(&locals, stack, 0)?;
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_aload_w() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_object(0, None)?;
        let stack = &mut OperandStack::with_max_size(1);
        aload_w(&locals, stack, 0)?;
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_aload_0() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_object(0, None)?;
        let stack = &mut OperandStack::with_max_size(1);
        aload_0(&locals, stack)?;
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_aload_1() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(2);
        locals.set_object(1, None)?;
        let stack = &mut OperandStack::with_max_size(1);
        aload_1(&locals, stack)?;
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_aload_2() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(3);
        locals.set_object(2, None)?;
        let stack = &mut OperandStack::with_max_size(1);
        aload_2(&locals, stack)?;
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_aload_3() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(4);
        locals.set_object(3, None)?;
        let stack = &mut OperandStack::with_max_size(1);
        aload_3(&locals, stack)?;
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_astore() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        astore(locals, stack, 0)?;
        assert!(locals.get_object(0)?.is_none());
        Ok(())
    }

    #[test]
    fn test_astore_w() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        astore_w(locals, stack, 0)?;
        assert!(locals.get_object(0)?.is_none());
        Ok(())
    }

    #[test]
    fn test_astore_0() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(1);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        astore_0(locals, stack)?;
        assert!(locals.get_object(0)?.is_none());
        Ok(())
    }

    #[test]
    fn test_astore_1() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(2);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        astore_1(locals, stack)?;
        assert!(locals.get_object(1)?.is_none());
        Ok(())
    }

    #[test]
    fn test_astore_2() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(3);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        astore_2(locals, stack)?;
        assert!(locals.get_object(2)?.is_none());
        Ok(())
    }

    #[test]
    fn test_astore_3() -> Result<()> {
        let locals = &mut LocalVariables::with_max_size(4);
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        astore_3(locals, stack)?;
        assert!(locals.get_object(3)?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_aaload() -> Result<()> {
        let (_vm, thread, _frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let class = thread.class("[Ljava/lang/Object;").await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::ByteArray(vec![42i8]),
        );
        let reference = Reference::try_from((class, vec![object.clone()]))?;
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        aaload(stack)?;
        assert_eq!(object, stack.pop()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_aaload_invalid_value() -> Result<()> {
        let (_vm, thread, _frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        stack.push_int(2)?;
        let result = aaload(stack);
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "reference array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_aaload_invalid_index_negative() -> Result<()> {
        let (_vm, thread, _frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let class = thread.class("[Ljava/lang/Object;").await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::ByteArray(vec![42i8]),
        );
        let reference = Reference::try_from((class, vec![object]))?;
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        let result = aaload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_aaload_invalid_index() -> Result<()> {
        let (_vm, thread, _frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(2);
        let class = thread.class("[Ljava/lang/Object;").await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::ByteArray(vec![42i8]),
        );
        let reference = Reference::try_from((class, vec![object]))?;
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        let result = aaload(stack);
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[test]
    fn test_aaload_null_pointer() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(2);
        stack.push_object(None)?;
        stack.push_int(0)?;
        let result = aaload(stack);
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_aastore() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let class = thread.class("[Ljava/lang/Object;").await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::ByteArray(vec![3i8]),
        );
        let reference = Reference::try_from((class, vec![object.clone()]))?;
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(0)?;
        stack.push(object)?;
        aastore(&frame, stack).await?;
        Ok(())
    }

    #[tokio::test]
    async fn aastore_rejects_incompatible_value_without_store() -> Result<()> {
        let (vm, thread, frame) = crate::test::frame().await?;
        let array_class = thread.class("[Ljava/lang/String;").await?;
        let array = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((array_class, vec![Value::Object(None)]))?,
        )
        .await?;
        let class = thread.class("java/lang/Object").await?;
        let value = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::Object(Object::new_in_async(vm.garbage_collector(), class).await?),
        )
        .await?;
        let mut stack = OperandStack::with_max_size(3);
        stack.push(array.clone())?;
        stack.push_int(0)?;
        stack.push(value)?;
        let result = aastore(&frame, &mut stack).await;
        assert!(
            matches!(result, Err(JavaError(ArrayStoreException(_)))),
            "{result:?}"
        );
        assert!(
            array
                .as_class_vec_ref()?
                .1
                .first()
                .is_some_and(Value::is_null)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_aastore_invalid_value() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let reference = Reference::from(vec![42i32]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object.clone())?;
        stack.push_int(0)?;
        stack.push(object)?;
        let result = aastore(&frame, stack).await;
        assert!(matches!(
            result,
            Err(InvalidStackValue {
                expected,
                actual
            }) if expected == "reference array" && actual == "int[42]"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_aastore_invalid_index_negative() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let class = thread.class("[Ljava/lang/Object;").await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::ByteArray(vec![3i8]),
        );
        let reference = Reference::try_from((class, vec![object.clone()]))?;
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(-1)?;
        stack.push(object)?;
        let result = aastore(&frame, stack).await;
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == -1 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_aastore_invalid_index() -> Result<()> {
        let (_vm, thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let class = thread.class("[Ljava/lang/Object;").await?;
        let object = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::ByteArray(vec![3i8]),
        );
        let reference = Reference::try_from((class, vec![object.clone()]))?;
        let array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(array)?;
        stack.push_int(2)?;
        stack.push(object)?;
        let result = aastore(&frame, stack).await;
        assert!(matches!(
            result,
            Err(JavaError(ArrayIndexOutOfBoundsException { index, length }))
            if index == 2 && length == 1
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_aastore_null_pointer() -> Result<()> {
        let (_vm, _thread, frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(3);
        let object = Value::Object(None);
        stack.push_object(None)?;
        stack.push_int(0)?;
        stack.push(object)?;
        let result = aastore(&frame, stack).await;
        assert!(matches!(result, Err(JavaError(NullPointerException(None)))));
        Ok(())
    }

    #[tokio::test]
    async fn test_areturn_object() -> Result<()> {
        let (_vm, thread, _frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let reference = Reference::from(vec![42i8]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object)?;
        let result = areturn(stack)?;
        assert!(matches!(result, Return(Some(Value::Object(_)))));
        Ok(())
    }

    #[test]
    fn test_areturn_null() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let result = areturn(stack)?;
        assert!(matches!(result, Return(Some(Value::Object(None)))));
        Ok(())
    }

    #[test]
    fn test_areturn_invalid_type() -> Result<()> {
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_int(42)?;
        let result = areturn(stack);
        assert!(matches!(
            result,
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "object" && actual == "int(42)"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_new() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_index = constant_pool.add_class("Minimum")?;
        let stack = &mut OperandStack::with_max_size(1);
        let process_result = new(&frame, stack, class_index).await?;
        assert_eq!(process_result, Continue);
        let object = stack.pop()?;
        let Value::Object(Some(reference)) = object else {
            panic!("Expected object");
        };
        let guard = reference.as_reference()?;
        assert!(matches!(guard, FlatReference::Object(_)));
        Ok(())
    }

    fn get_class_index(frame: &mut Frame, class_name: &str) -> Result<u16> {
        let class = frame.class_mut();
        let constant_pool = Arc::get_mut(class).expect("class").constant_pool_mut();
        let class_index = constant_pool.add_class(class_name)?;
        Ok(class_index)
    }

    #[tokio::test]
    async fn test_checkcast_null() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let class_index = get_class_index(&mut frame, "java/lang/Object")?;
        let result = checkcast(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_checkcast_string_to_object() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let string = "foo".to_object(&thread).await?;
        stack.push(string)?;
        let class_index = get_class_index(&mut frame, "java/lang/Object")?;
        let result = checkcast(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_checkcast_object_to_string() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let object_class = thread.class("java/lang/Object").await?;
        let object = Object::new(object_class)?;
        stack.push(Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(object),
        ))?;
        let class_index = get_class_index(&mut frame, "java/lang/String")?;
        let result = checkcast(&frame, stack, class_index).await;
        assert!(matches!(
            result,
            Err(JavaError(ClassCastException { source_class_name, target_class_name}))
            if source_class_name == "java.lang.Object" && target_class_name == "java.lang.String"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_checkcast_string_array_to_object_array() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let string_class = thread.class("[Ljava/lang/String;").await?;
        let reference =
            Reference::new_array(thread.vm()?.garbage_collector(), string_class, Vec::new());
        let string_array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(string_array)?;
        let class_index = get_class_index(&mut frame, "[Ljava/lang/Object;")?;
        let result = checkcast(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_null() -> Result<()> {
        let (_vm, _thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        stack.push_object(None)?;
        let class_index = get_class_index(&mut frame, "java/lang/Object")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_string_to_object() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let string = "foo".to_object(&thread).await?;
        stack.push(string)?;
        let class_index = get_class_index(&mut frame, "java/lang/Object")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_object_to_string() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let object_class = thread.class("java/lang/Object").await?;
        let object = Object::new(object_class)?;
        stack.push(Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::Object(object),
        ))?;
        let class_index = get_class_index(&mut frame, "java/lang/String")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_string_array_to_object() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let string_class = thread.class("[Ljava/lang/String;").await?;
        let reference = Reference::try_from((string_class, Vec::<Value>::new()))?;
        let string_array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(string_array)?;
        let class_index = get_class_index(&mut frame, "java/lang/Object")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_object_array_to_string() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let object_class = thread.class("[Ljava/lang/Object;").await?;
        let reference = Reference::try_from((object_class, Vec::<Value>::new()))?;
        let object_array = Value::new_object(thread.vm()?.garbage_collector(), reference);
        stack.push(object_array)?;
        let class_index = get_class_index(&mut frame, "java/lang/String")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_int_array_to_int_array() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let int_array = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(vec![0i32; 0]),
        );
        stack.push(int_array)?;
        let class_index = get_class_index(&mut frame, "[I")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(1, stack.pop_int()?);
        Ok(())
    }

    #[tokio::test]
    async fn test_instanceof_long_array_to_int_array() -> Result<()> {
        let (_vm, thread, mut frame) = crate::test::frame().await?;
        let stack = &mut OperandStack::with_max_size(1);
        let long_array = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(Vec::<i64>::new()),
        );
        stack.push(long_array)?;
        let class_index = get_class_index(&mut frame, "[I")?;
        let result = instanceof(&frame, stack, class_index).await?;
        assert_eq!(Continue, result);
        assert_eq!(0, stack.pop_int()?);
        Ok(())
    }

    fn make_bootstrap_caller_frame(
        thread: &Arc<Thread>,
        loader: &Arc<ristretto_classloader::ClassLoader>,
        caller_name: &str,
        target_name: &str,
    ) -> Result<(Frame, u16)> {
        use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class(caller_name)?;
        let target_index = constant_pool.add_class(target_name)?;
        let name_index = constant_pool.add_utf8("test")?;
        let descriptor_index = constant_pool.add_utf8("()V")?;
        let method_def = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index,
            descriptor_index,
            ..Default::default()
        };
        let class_file = ClassFile {
            constant_pool,
            this_class,
            methods: vec![method_def],
            ..Default::default()
        };
        let class = Class::from(Some(Arc::downgrade(loader)), class_file)?;
        let method = class.try_get_method("test", "()V")?;
        let frame = Frame::new(&Arc::downgrade(thread), &class, &method);
        Ok((frame, target_index))
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "covers primitive array Cloneable/Serializable instanceof and InstrumentationManager short-circuit guards"
    )]
    async fn test_instanceof_primitive_arrays_cloneable_serializable_and_transformers() -> Result<()>
    {
        use ristretto_classfile::JavaStr;
        use ristretto_classloader::{ClassLoader, ClassLoaderType, ClassPath};
        use ristretto_types::{AgentCapabilities, InstrumentationManager};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let vm_bootstrap = vm.root_class_loader().bootstrap().await?;

        // Use a fresh empty bootstrap loader so neither `Cloneable`, `Serializable`, nor
        // `UnloadedTestTarget` is loaded locally, directly exercising the short-circuit guard.
        let empty_bootstrap =
            ClassLoader::new_builtin(ClassLoaderType::Bootstrap, ClassPath::new(Vec::new()));
        let cloneable_name = JavaStr::try_from_str("java/lang/Cloneable")?;
        let serializable_name = JavaStr::try_from_str("java/io/Serializable")?;
        let unloaded_lang_name = JavaStr::try_from_str("java/lang/UnloadedTestTarget")?;
        assert!(
            empty_bootstrap
                .find_loaded_local(cloneable_name)
                .await
                .is_none()
        );
        assert!(
            empty_bootstrap
                .find_loaded_local(serializable_name)
                .await
                .is_none()
        );
        assert!(
            empty_bootstrap
                .find_loaded_local(unloaded_lang_name)
                .await
                .is_none()
        );

        let (lang_empty_frame, _) = make_bootstrap_caller_frame(
            &thread,
            &empty_bootstrap,
            "java/lang/TestBootstrapCaller",
            "java/lang/Cloneable",
        )?;
        let (io_empty_frame, _) = make_bootstrap_caller_frame(
            &thread,
            &empty_bootstrap,
            "java/io/TestBootstrapCaller",
            "java/io/Serializable",
        )?;

        let byte_array = Value::new_object(gc, Reference::from(vec![1i8, 2, 3]));
        let Value::Object(Some(byte_arr_obj)) = &byte_array else {
            panic!("expected byte[] object");
        };
        let int_array = Value::new_object(gc, Reference::from(vec![10i32, 20]));
        let Value::Object(Some(int_arr_obj)) = &int_array else {
            panic!("expected int[] object");
        };
        assert!(byte_arr_obj.is_primitive_array());
        assert!(int_arr_obj.is_primitive_array());

        let object_class = thread.class("java/lang/Object").await?;
        let plain_object = Value::new_object(gc, Reference::Object(Object::new(object_class)?));
        let Value::Object(Some(plain_obj)) = &plain_object else {
            panic!("expected Object");
        };
        assert!(!plain_obj.is_primitive_array());

        // Primitive arrays must never short-circuit to `false` (even for unloaded same-package
        // `java/lang/Cloneable`, `java/io/Serializable`, or other unloaded classes).
        for (frame, target) in [
            (&lang_empty_frame, cloneable_name),
            (&io_empty_frame, serializable_name),
            (&lang_empty_frame, unloaded_lang_name),
        ] {
            for arr in [byte_arr_obj, int_arr_obj] {
                assert!(!can_short_circuit_unloaded_instanceof(frame, &thread, arr, target).await);
            }
        }

        // `Cloneable` / `Serializable` never short-circuit even for non-primitive-array objects.
        for (frame, target) in [
            (&lang_empty_frame, cloneable_name),
            (&io_empty_frame, serializable_name),
        ] {
            assert!(
                !can_short_circuit_unloaded_instanceof(frame, &thread, plain_obj, target).await
            );
        }

        // End-to-end `instanceof` from real `java/lang/*` and `java/io/*` bootstrap callers:
        // `byte[]` and `int[]` must both return `1` (`true`) for `Cloneable` and `Serializable`.
        let (lang_frame, cloneable_idx) = make_bootstrap_caller_frame(
            &thread,
            &vm_bootstrap,
            "java/lang/PrimArrayInstanceofCaller",
            "java/lang/Cloneable",
        )?;
        let (io_frame, serializable_idx) = make_bootstrap_caller_frame(
            &thread,
            &vm_bootstrap,
            "java/io/PrimArrayInstanceofCaller",
            "java/io/Serializable",
        )?;
        for arr in [&byte_array, &int_array] {
            let stack = &mut OperandStack::with_max_size(1);
            stack.push(arr.clone())?;
            assert_eq!(
                Continue,
                instanceof(&lang_frame, stack, cloneable_idx).await?
            );
            assert_eq!(1, stack.pop_int()?);

            stack.push(arr.clone())?;
            assert_eq!(
                Continue,
                instanceof(&io_frame, stack, serializable_idx).await?
            );
            assert_eq!(1, stack.pop_int()?);
        }

        // Plain object against an unloaded same-package bootstrap class short-circuits before any
        // transformer is registered, and stops short-circuiting once an active transformer exists.
        assert!(
            can_short_circuit_unloaded_instanceof(
                &lang_empty_frame,
                &thread,
                plain_obj,
                unloaded_lang_name,
            )
            .await
        );
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        mgr.register_agent(
            "test-agent.jar".to_owned(),
            AgentCapabilities::default(),
            true,
        );
        assert!(
            !can_short_circuit_unloaded_instanceof(
                &lang_empty_frame,
                &thread,
                plain_obj,
                unloaded_lang_name,
            )
            .await
        );
        Ok(())
    }
}
