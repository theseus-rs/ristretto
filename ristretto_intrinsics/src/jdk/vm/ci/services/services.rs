use crate::properties::merged_system_properties;
use ristretto_classfile::JAVA_25;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Size in bytes of a native linked-list property node: `(next: i64, key: i64, value: i64)`.
const NODE_SIZE: usize = 24;
const NEXT_OFFSET: i32 = 0;
const KEY_OFFSET: i32 = 8;
const VALUE_OFFSET: i32 = 16;

/// Cached native-memory linked list of VM system properties used by `jdk.vm.ci.services.Services`.
///
/// The underlying `NativeMemory` block stays valid for the lifetime of the VM so lazy
/// `SystemProperties$Value` reads remain safe after `readSystemPropertiesInfo` returns.
struct SavedPropertiesBuffer {
    head_address: i64,
}

fn build_saved_properties_buffer<V: VM>(vm: &V) -> Result<SavedPropertiesBuffer> {
    let props_map = merged_system_properties(vm)?;
    if props_map.is_empty() {
        return Ok(SavedPropertiesBuffer { head_address: 0 });
    }

    let mut entries: Vec<(String, String)> = props_map.into_iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let nodes_bytes = entries
        .len()
        .checked_mul(NODE_SIZE)
        .ok_or_else(|| InternalError("JVMCI properties node table overflow".to_string()))?;

    let mut strings_len = 0usize;
    for (key, value) in &entries {
        strings_len = strings_len
            .checked_add(key.len() + 1)
            .and_then(|n| n.checked_add(value.len() + 1))
            .ok_or_else(|| InternalError("JVMCI properties string table overflow".to_string()))?;
    }

    let total_bytes = nodes_bytes
        .checked_add(strings_len)
        .ok_or_else(|| InternalError("JVMCI properties allocation overflow".to_string()))?;

    let base_address = vm.native_memory().allocate(total_bytes).ok_or_else(|| {
        InternalError("Failed to allocate native memory for JVMCI properties".to_string())
    })?;

    let mut buffer = vec![0u8; total_bytes];
    let mut string_cursor = nodes_bytes;

    for (index, (key, value)) in entries.iter().enumerate() {
        let key_bytes = key.as_bytes();
        let key_offset = string_cursor;
        if let Some(dst) = buffer.get_mut(key_offset..key_offset + key_bytes.len()) {
            dst.copy_from_slice(key_bytes);
        }
        // Trailing NUL byte is already zeroed.
        string_cursor += key_bytes.len() + 1;

        let val_bytes = value.as_bytes();
        let val_offset = string_cursor;
        if let Some(dst) = buffer.get_mut(val_offset..val_offset + val_bytes.len()) {
            dst.copy_from_slice(val_bytes);
        }
        string_cursor += val_bytes.len() + 1;

        let next_address = if index + 1 < entries.len() {
            let next_offset = i64::try_from((index + 1) * NODE_SIZE)?;
            base_address.saturating_add(next_offset)
        } else {
            0
        };
        let key_address = base_address.saturating_add(i64::try_from(key_offset)?);
        let val_address = base_address.saturating_add(i64::try_from(val_offset)?);

        let node_start = index * NODE_SIZE;
        if let Some(dst) = buffer.get_mut(node_start..node_start + 8) {
            dst.copy_from_slice(&next_address.to_ne_bytes());
        }
        if let Some(dst) = buffer.get_mut(node_start + 8..node_start + 16) {
            dst.copy_from_slice(&key_address.to_ne_bytes());
        }
        if let Some(dst) = buffer.get_mut(node_start + 16..node_start + 24) {
            dst.copy_from_slice(&val_address.to_ne_bytes());
        }
    }

    vm.native_memory().write_bytes(base_address, &buffer);
    Ok(SavedPropertiesBuffer {
        head_address: base_address,
    })
}

#[intrinsic_method(
    "jdk/vm/ci/services/Services.readSystemPropertiesInfo([I)J",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn read_system_properties_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(offsets_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("offsets is null".to_string())).into());
    };
    let offsets_val = Value::Object(Some(offsets_obj));
    {
        let mut offsets = offsets_val.as_int_vec_mut()?;
        if offsets.len() < 3 {
            return Err(ArrayIndexOutOfBoundsException {
                index: 2,
                length: offsets.len(),
            }
            .into());
        }
        if let Some(slot) = offsets.get_mut(0) {
            *slot = NEXT_OFFSET;
        }
        if let Some(slot) = offsets.get_mut(1) {
            *slot = KEY_OFFSET;
        }
        if let Some(slot) = offsets.get_mut(2) {
            *slot = VALUE_OFFSET;
        }
    }

    let vm = thread.vm()?;
    if let Some(cached) = vm.resource_manager().get::<SavedPropertiesBuffer>() {
        return Ok(Some(Value::Long(cached.head_address)));
    }
    let built = build_saved_properties_buffer(&*vm)?;
    let head = built.head_address;
    let stored = vm.resource_manager().get_or_init(|| built)?;
    if stored.head_address != head && head != 0 {
        vm.native_memory().free(head);
    }
    Ok(Some(Value::Long(stored.head_address)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_read_system_properties_info_null_offsets() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            read_system_properties_info(thread, Parameters::new(vec![Value::Object(None)]));
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
    }

    #[tokio::test]
    async fn test_read_system_properties_info_populates_linked_list() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let offsets = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 3]));
        let result =
            read_system_properties_info(thread.clone(), Parameters::new(vec![offsets.clone()]))?;
        let head = result.expect("head address").as_i64()?;
        assert_ne!(head, 0);

        let offsets_slice = offsets.as_int_vec_ref()?;
        assert_eq!(&*offsets_slice, &[0, 8, 16]);

        // Walk the linked list in NativeMemory and verify java.home & java.vm.name exist.
        let mut cursor = head;
        let mut seen = ahash::AHashMap::new();
        while cursor != 0 {
            let next = vm.native_memory().read_i64(cursor).expect("next");
            let key_ptr = vm.native_memory().read_i64(cursor + 8).expect("key_ptr");
            let val_ptr = vm.native_memory().read_i64(cursor + 16).expect("val_ptr");
            let key = String::from_utf8(vm.native_memory().read_cstring(key_ptr)).expect("utf8");
            let val = String::from_utf8(vm.native_memory().read_cstring(val_ptr)).expect("utf8");
            seen.insert(key, val);
            cursor = next;
        }
        assert!(seen.contains_key("java.home"));
        assert!(seen.contains_key("java.vm.name"));
        assert!(seen.contains_key("java.specification.version"));
        assert!(seen.contains_key("java.vm.specification.version"));

        // Second call returns the exact same cached head address.
        let second = read_system_properties_info(thread, Parameters::new(vec![offsets]))?;
        assert_eq!(second, Some(Value::Long(head)));
        Ok(())
    }

    #[tokio::test]
    async fn test_read_system_properties_info_short_offsets_array() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let short_offsets =
            Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 2]));
        let result = read_system_properties_info(thread, Parameters::new(vec![short_offsets]));
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException {
                    index: 2,
                    length: 2
                }
            ))
        ));
        Ok(())
    }
}
