use super::mode::AccessMode;
use crate::bounds;
use ristretto_classloader::{FlatReference, Value};
use ristretto_types::Error::{InternalError, PoisonedLock};
use ristretto_types::JavaError::{
    ArrayIndexOutOfBoundsException, ArrayStoreException, NullPointerException,
};
use ristretto_types::method_resolution::receiver_class;
use ristretto_types::{Assignable, Result, Thread, VM};
use std::sync::atomic::Ordering;

pub(super) async fn dispatch_field_static<T: Thread + 'static>(
    thread: &T,
    mode: AccessMode,
    handle: &Value,
    field_offset: usize,
    operands: &[Value],
    initialize: bool,
) -> Result<Option<Value>> {
    let base = handle.as_object_ref()?.value("base")?;
    // Only the lazy wrapper supplies an initialization barrier. Older factories can
    // initialize a lookup class without initializing the interface declaring the field.
    let class = if initialize {
        crate::java::lang::class::get_class(thread, &base).await?
    } else {
        crate::java::lang::class::get_class_no_init(thread, &base).await?
    };
    let (field, storage) = class.static_field_value(field_offset)?;
    Ok(if mode.read_only() {
        Some(
            storage
                .read()
                .map_err(|e| PoisonedLock(e.to_string()))?
                .clone(),
        )
    } else {
        let mut slot = storage.write().map_err(|e| PoisonedLock(e.to_string()))?;
        let (result, new) = mode.update(slot.clone(), operands)?;
        if let Some(value) = new {
            *slot = field.checked_value(value)?;
        }
        result
    })
}

pub(super) fn dispatch_field_instance(
    mode: AccessMode,
    offset: usize,
    args: &[Value],
) -> Result<Option<Value>> {
    let (target, operands) = args
        .split_first()
        .ok_or_else(|| InternalError("Missing VarHandle receiver".into()))?;
    if target.is_null() {
        return Err(NullPointerException(None).into());
    }
    if let Some(ordering) = mode.load_ordering() {
        return Ok(Some(
            target.as_object_ref()?.value_ordered(offset, ordering)?,
        ));
    }
    if let Some(ordering) = mode.store_ordering() {
        let value = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        target
            .as_object_mut()?
            .set_value_ordered(offset, value.clone(), ordering)?;
        return Ok(None);
    }
    let object = target.as_object_ref()?;
    if mode.is_cas() {
        let expected = bounds::index(operands, 0, "VarHandle expected value")?;
        let replacement = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let (witness, succeeded) =
            object.compare_exchange_slot(offset, expected, replacement.clone())?;
        let result = if mode.returns_witness() {
            witness
        } else {
            Value::from(succeeded)
        };
        return Ok(Some(result));
    }
    let mut current = object.value_ordered(offset, Ordering::SeqCst)?;
    loop {
        let (result, new) = mode.update(current.clone(), operands)?;
        let Some(replacement) = new else {
            return Ok(result);
        };
        let (witness, succeeded) = object.compare_exchange_slot(offset, &current, replacement)?;
        if succeeded {
            return Ok(result);
        }
        current = witness;
    }
}

pub(super) async fn dispatch_array<T: Thread + 'static>(
    thread: &T,
    mode: AccessMode,
    args: &[Value],
) -> Result<Option<Value>> {
    let [target, index, operands @ ..] = args else {
        return Err(InternalError("Missing VarHandle array coordinates".into()));
    };
    if target.is_null() {
        return Err(NullPointerException(None).into());
    }
    let index = index.as_i32()?;
    let Value::Object(Some(obj)) = target else {
        return Err(InternalError("Expected array".into()));
    };
    let Some(length) = obj.array_len() else {
        return Err(InternalError("Expected array".into()));
    };
    let Ok(idx) = usize::try_from(index) else {
        return Err(ArrayIndexOutOfBoundsException { index, length }.into());
    };
    if idx >= length {
        return Err(ArrayIndexOutOfBoundsException { index, length }.into());
    }
    if let Some(ordering) = mode.load_ordering() {
        return Ok(Some(obj.array_get_ordered(idx, ordering)?));
    }
    let array_class = match &*target.as_reference()? {
        FlatReference::Array(a) => Some(a.class.clone()),
        _ => None,
    };
    if let Some(class) = array_class
        && let Some(new) = operands.last().filter(|v| !v.is_null())
    {
        let loader = thread.vm()?.class_loader().read().await.clone();
        let component = loader
            .array_component_class(&class)
            .await?
            .ok_or_else(|| InternalError("Missing array component class".into()))?;
        let component = thread.resolve_class(&component, false).await?;
        let source = receiver_class(thread, new).await?;
        if !component.is_assignable_from(thread, &source).await? {
            return Err(ArrayStoreException(source.name().to_owned()).into());
        }
    }
    if let Some(ordering) = mode.store_ordering() {
        let value = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        obj.array_set_ordered(idx, value.clone(), ordering)?;
        return Ok(None);
    }
    if mode.is_cas() {
        let expected = bounds::index(operands, 0, "VarHandle expected value")?;
        let replacement = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let (witness, succeeded) =
            obj.array_compare_exchange(idx, expected, replacement.clone())?;
        let result = if mode.returns_witness() {
            witness
        } else {
            Value::from(succeeded)
        };
        return Ok(Some(result));
    }
    let mut current = obj.array_get_ordered(idx, Ordering::SeqCst)?;
    loop {
        let (result, new) = mode.update(current.clone(), operands)?;
        let Some(replacement) = new else {
            return Ok(result);
        };
        let (witness, succeeded) = obj.array_compare_exchange(idx, &current, replacement)?;
        if succeeded {
            return Ok(result);
        }
        current = witness;
    }
}
