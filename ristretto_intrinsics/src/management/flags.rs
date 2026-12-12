//! Shared implementation for `sun.management.Flag` (JDK 8) and
//! `com.sun.management.internal.Flag` (JDK 11+).

use crate::management::state::{ManagementState, VmFlagEntry, VmFlagOrigin, VmFlagValue};
use ristretto_classloader::{FlatReferenceMut, Reference, Value};
use ristretto_types::JavaError::{IllegalArgumentException, NullPointerException};
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Returns the number of registered internal VM flags.
pub(crate) fn get_internal_flag_count<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let count = i32::try_from(state.flags.read().len()).unwrap_or(i32::MAX);
    Ok(Some(Value::Int(count)))
}

/// Returns a `String[]` containing all registered VM flag names.
pub(crate) async fn get_all_flag_names<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let names: Vec<String> = state.flags.read().keys().cloned().collect();
    let mut elements = Vec::with_capacity(names.len());
    for name in names {
        elements.push(name.to_object(thread.as_ref()).await?);
    }
    let array_class = thread.class("[Ljava/lang/String;").await?;
    let reference = Reference::try_from((array_class, elements))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

async fn entry_to_java_flag<T: Thread + 'static>(
    thread: &Arc<T>,
    flag_class_name: &str,
    entry: &VmFlagEntry,
) -> Result<Value> {
    let name_val = entry.name.as_str().to_object(thread.as_ref()).await?;
    let value_obj = match &entry.value {
        VmFlagValue::Bool(b) => {
            thread
                .try_invoke(
                    "java.lang.Boolean",
                    "valueOf(Z)Ljava/lang/Boolean;",
                    &[Value::from(*b)],
                )
                .await?
        }
        VmFlagValue::Long(l) => {
            thread
                .try_invoke(
                    "java.lang.Long",
                    "valueOf(J)Ljava/lang/Long;",
                    &[Value::Long(*l)],
                )
                .await?
        }
        VmFlagValue::Double(d) => {
            thread
                .try_invoke(
                    "java.lang.Double",
                    "valueOf(D)Ljava/lang/Double;",
                    &[Value::Double(*d)],
                )
                .await?
        }
        VmFlagValue::String(s) => s.as_str().to_object(thread.as_ref()).await?,
    };
    let origin_class = thread.class("com/sun/management/VMOption$Origin").await?;
    let origin_val = origin_class.static_value(entry.origin.java_enum_name())?;
    thread
        .object(
            flag_class_name,
            "Ljava/lang/String;Ljava/lang/Object;ZZLcom/sun/management/VMOption$Origin;",
            &[
                name_val,
                value_obj,
                Value::from(entry.writeable),
                Value::from(entry.external),
                origin_val,
            ],
        )
        .await
}

/// Populates `flags_arr` with `Flag` instances for `names` (or all flags when `names` is null).
pub(crate) async fn get_flags<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
    flag_class_name: &str,
) -> Result<Option<Value>> {
    let count = parameters.pop_int()?;
    let flags_ref = parameters.pop_reference()?;
    let names_ref = parameters.pop_reference()?;

    let Some(flags_obj) = flags_ref else {
        return Err(NullPointerException(Some("flags array is null".to_string())).into());
    };
    if count <= 0 {
        return Ok(Some(Value::Int(0)));
    }
    let limit = usize::try_from(count).unwrap_or(0);
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;

    let mut resolved: Vec<Option<VmFlagEntry>> = Vec::new();
    let mut num_found: i32 = 0;

    if let Some(names_obj) = names_ref {
        let name_vals: Vec<Value> = {
            let (_cls, elems) = names_obj.as_class_vec_ref()?;
            elems
        };
        let table = state.flags.read();
        for val in name_vals.into_iter().take(limit) {
            if val.is_null() {
                resolved.push(None);
                continue;
            }
            let name = val.as_string()?;
            if let Some(entry) = table.get(&name) {
                resolved.push(Some(entry.clone()));
                num_found = num_found.saturating_add(1);
            } else {
                resolved.push(None);
            }
        }
    } else {
        let table = state.flags.read();
        for entry in table.values().take(limit) {
            resolved.push(Some(entry.clone()));
            num_found = num_found.saturating_add(1);
        }
    }

    let mut flag_values = Vec::with_capacity(resolved.len());
    for opt in &resolved {
        if let Some(entry) = opt {
            flag_values.push(entry_to_java_flag(thread, flag_class_name, entry).await?);
        } else {
            flag_values.push(Value::Object(None));
        }
    }

    let mut guard = flags_obj.as_reference_mut()?;
    if let FlatReferenceMut::Array(arr) = &mut guard {
        let cap = arr.len().min(flag_values.len());
        for (idx, val) in flag_values.into_iter().take(cap).enumerate() {
            arr.set(idx, val)?;
        }
    }
    Ok(Some(Value::Int(num_found)))
}

fn pop_flag_name(parameters: &mut Parameters) -> Result<String> {
    let Some(name_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("flag name is null".to_string())).into());
    };
    Ok(name_obj.as_object_view()?.as_string()?)
}

pub(crate) fn set_boolean_value<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_bool()?;
    let name = pop_flag_name(&mut parameters)?;
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let mut table = state.flags.write();
    let Some(entry) = table.get_mut(&name) else {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" does not exist")).into(),
        );
    };
    if !entry.writeable {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not writeable")).into(),
        );
    }
    if !matches!(entry.value, VmFlagValue::Bool(_)) {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not a boolean")).into(),
        );
    }
    entry.value = VmFlagValue::Bool(value);
    entry.origin = VmFlagOrigin::Management;
    drop(table);
    if name == "PrintGC" {
        vm.garbage_collector().set_verbose(value);
    }
    Ok(None)
}

pub(crate) fn set_long_value<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_long()?;
    let name = pop_flag_name(&mut parameters)?;
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let mut table = state.flags.write();
    let Some(entry) = table.get_mut(&name) else {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" does not exist")).into(),
        );
    };
    if !entry.writeable {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not writeable")).into(),
        );
    }
    if !matches!(entry.value, VmFlagValue::Long(_)) {
        return Err(IllegalArgumentException(format!("VM option \"{name}\" is not a long")).into());
    }
    entry.value = VmFlagValue::Long(value);
    entry.origin = VmFlagOrigin::Management;
    Ok(None)
}

pub(crate) fn set_double_value<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_double()?;
    let name = pop_flag_name(&mut parameters)?;
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let mut table = state.flags.write();
    let Some(entry) = table.get_mut(&name) else {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" does not exist")).into(),
        );
    };
    if !entry.writeable {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not writeable")).into(),
        );
    }
    if !matches!(entry.value, VmFlagValue::Double(_)) {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not a double")).into(),
        );
    }
    entry.value = VmFlagValue::Double(value);
    entry.origin = VmFlagOrigin::Management;
    Ok(None)
}

pub(crate) fn set_string_value<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value_ref = parameters.pop_reference()?;
    let value = match value_ref {
        Some(obj) => obj.as_object_view()?.as_string()?,
        None => String::new(),
    };
    let name = pop_flag_name(&mut parameters)?;
    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let mut table = state.flags.write();
    let Some(entry) = table.get_mut(&name) else {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" does not exist")).into(),
        );
    };
    if !entry.writeable {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not writeable")).into(),
        );
    }
    if !matches!(entry.value, VmFlagValue::String(_)) {
        return Err(
            IllegalArgumentException(format!("VM option \"{name}\" is not a string")).into(),
        );
    }
    entry.value = VmFlagValue::String(value);
    entry.origin = VmFlagOrigin::Management;
    Ok(None)
}
