pub(crate) mod buffers;
pub(crate) mod events;
pub(crate) mod lifecycle;
pub(crate) mod settings;
pub(crate) mod stack_and_threads;
#[cfg(test)]
mod tests;

pub use buffers::*;
pub use events::*;
pub use lifecycle::*;
pub use settings::*;
pub use stack_and_threads::*;

use crate::jdk::jfr::internal::state::{JfrInner, JfrState};
use ristretto_classloader::Value;
use ristretto_types::{Result, Thread};
use std::sync::Arc;

fn jfr_state<T: Thread + 'static>(thread: &Arc<T>) -> Result<Arc<JfrState>> {
    let vm = thread.vm()?;
    JfrState::for_vm(&*vm)
}

fn read_java_thread_tid(thread_obj: &Value) -> i64 {
    if thread_obj.is_null() {
        return 0;
    }
    let Ok(obj) = thread_obj.as_object_ref() else {
        return 0;
    };
    obj.value("tid")
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

fn read_java_thread_name(thread_obj: &Value) -> String {
    let Ok(obj) = thread_obj.as_object_ref() else {
        return String::new();
    };
    let Ok(name_val) = obj.value("name") else {
        return String::new();
    };
    if name_val.is_null() {
        return String::new();
    }
    // Java 11+: String; Java 8: char[].
    if let Ok(s) = name_val.as_string() {
        return s;
    }
    if let Ok(chars) = name_val.as_char_vec_ref() {
        return String::from_utf16_lossy(&chars);
    }
    String::new()
}

fn is_virtual_java_thread(thread_obj: &Value) -> bool {
    let Ok(obj) = thread_obj.as_object_ref() else {
        return false;
    };
    let mut current = Some(Arc::clone(obj.class()));
    while let Some(cls) = current {
        let name = cls.name();
        if name == "java/lang/BaseVirtualThread" || name == "java/lang/VirtualThread" {
            return true;
        }
        current = cls.parent().ok().flatten();
    }
    false
}

fn intern_thread_group_recursive(inner: &mut JfrInner, group_val: &Value, depth: usize) -> i64 {
    if depth >= 16 || group_val.is_null() {
        return 0;
    }
    let (parent_val, name) = {
        let Ok(obj) = group_val.as_object_ref() else {
            return 0;
        };
        let parent_val = obj.value("parent").unwrap_or_else(|_| Value::null());
        let name = obj
            .value("name")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| v.as_string().ok())
            .unwrap_or_default();
        (parent_val, name)
    };
    let parent_id = intern_thread_group_recursive(inner, &parent_val, depth + 1);
    inner.pools.intern_thread_group(parent_id, name)
}

fn register_java_thread(inner: &mut JfrInner, thread_obj: &Value, fallback_tid: i64) -> i64 {
    if thread_obj.is_null() {
        return 0;
    }
    let tid = {
        let raw = read_java_thread_tid(thread_obj);
        if raw > 0 { raw } else { fallback_tid.max(1) }
    };
    let java_name = read_java_thread_name(thread_obj);
    let is_virtual = is_virtual_java_thread(thread_obj);

    // Java 8-17: Thread.group; Java 21+: Thread.holder.group.
    let group_val = {
        let Ok(obj) = thread_obj.as_object_ref() else {
            return tid;
        };
        if let Ok(group) = obj.value("group") {
            group
        } else if let Ok(holder) = obj.value("holder")
            && !holder.is_null()
            && let Ok(holder_obj) = holder.as_object_ref()
        {
            holder_obj.value("group").unwrap_or_else(|_| Value::null())
        } else {
            Value::Object(None)
        }
    };
    let group_id = intern_thread_group_recursive(inner, &group_val, 0);

    inner.pools.threads.insert(
        tid,
        crate::jdk::jfr::internal::state::ThreadEntry {
            os_name: java_name.clone(),
            os_thread_id: tid,
            java_name,
            java_thread_id: tid,
            group_id,
            is_virtual,
        },
    );
    tid
}

fn read_string_array(val: &Value) -> Result<Vec<String>> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    let (_cls, elements) = val.as_class_vec_ref()?;
    let mut out = Vec::with_capacity(elements.len());
    for elem in &elements {
        if elem.is_null() {
            out.push(String::new());
        } else {
            out.push(elem.as_string()?);
        }
    }
    Ok(out)
}

fn read_int_array(val: &Value) -> Result<Vec<i32>> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    let guard = val.as_int_vec_ref()?;
    Ok(guard.to_vec())
}

fn read_byte_array(val: &Value) -> Result<Vec<u8>> {
    let guard = val.as_byte_vec_ref()?;
    Ok(guard.iter().map(|&b| b.cast_unsigned()).collect())
}
