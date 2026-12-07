//! JDK 17 incubating `jdk.internal.foreign.abi.ProgrammableInvoker` intrinsics backed by
//! Ristretto's native downcall engine.

use crate::foreign_memory;
use crate::jdk::internal::foreign::abi::native_call::{
    DowncallFrame, invoke_raw_downcall, map_in_gpr_slot, map_out_gpr_slot,
};
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::{FlatReference, GcObject, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::Arc;

const FIRST_ADAPTER_HANDLE: i64 = 0x6400_0000_0000_0000;
static NEXT_ADAPTER_HANDLE: AtomicI64 = AtomicI64::new(FIRST_ADAPTER_HANDLE);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Jdk17VMStorage {
    pub(crate) storage_type: i32,
    pub(crate) index: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct Jdk17AbiDescriptor {
    pub(crate) input_storage: Vec<Vec<Jdk17VMStorage>>,
    pub(crate) output_storage: Vec<Vec<Jdk17VMStorage>>,
    pub(crate) shadow_space: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct Jdk17BufferLayout {
    pub(crate) size: i64,
    pub(crate) arguments_next_pc: i64,
    pub(crate) stack_args_bytes: i64,
    pub(crate) stack_args: i64,
    pub(crate) input_type_offsets: Vec<i64>,
    pub(crate) output_type_offsets: Vec<i64>,
}

#[derive(Clone, Debug)]
struct ProgrammableAdapter {
    abi: Jdk17AbiDescriptor,
    layout: Jdk17BufferLayout,
}

#[derive(Debug, Default)]
struct ProgrammableAdapters {
    adapters: parking_lot::RwLock<HashMap<i64, ProgrammableAdapter>>,
}

fn adapters<V: VM + ?Sized>(vm: &V) -> Result<Arc<ProgrammableAdapters>> {
    vm.resource_manager()
        .get_or_init(ProgrammableAdapters::default)
}

pub(crate) fn decode_jdk17_vm_storage(value: &Value) -> Result<Jdk17VMStorage> {
    let storage = value.as_object_ref()?;
    Ok(Jdk17VMStorage {
        storage_type: storage.value("type")?.as_i32()?,
        index: storage.value("index")?.as_i32()?,
    })
}

fn decode_jdk17_storage_matrix(value: &Value) -> Result<Vec<Vec<Jdk17VMStorage>>> {
    let (_, rows) = value.as_class_vec_ref()?;
    rows.iter()
        .map(|row| {
            let (_, elements) = row.as_class_vec_ref()?;
            elements
                .iter()
                .map(decode_jdk17_vm_storage)
                .collect::<Result<Vec<_>>>()
        })
        .collect()
}

pub(crate) fn decode_jdk17_abi(reference: &GcObject) -> Result<Jdk17AbiDescriptor> {
    let abi = reference.as_object_view()?;
    let input_storage = abi.value("inputStorage")?;
    let output_storage = abi.value("outputStorage")?;
    let shadow_space = abi.value("shadowSpace")?.as_i32()?;
    Ok(Jdk17AbiDescriptor {
        input_storage: decode_jdk17_storage_matrix(&input_storage)?,
        output_storage: decode_jdk17_storage_matrix(&output_storage)?,
        shadow_space,
    })
}

fn decode_long_array(value: &Value) -> Result<Vec<i64>> {
    let guard = value.as_reference()?;
    let FlatReference::LongArray(slice) = &*guard else {
        return Err(InternalError("expected long[] in BufferLayout".to_string()));
    };
    Ok(slice.to_vec())
}

pub(crate) fn decode_jdk17_buffer_layout(reference: &GcObject) -> Result<Jdk17BufferLayout> {
    let layout = reference.as_object_view()?;
    Ok(Jdk17BufferLayout {
        size: layout.value("size")?.as_i64()?,
        arguments_next_pc: layout.value("arguments_next_pc")?.as_i64()?,
        stack_args_bytes: layout.value("stack_args_bytes")?.as_i64()?,
        stack_args: layout.value("stack_args")?.as_i64()?,
        input_type_offsets: decode_long_array(&layout.value("input_type_offsets")?)?,
        output_type_offsets: decode_long_array(&layout.value("output_type_offsets")?)?,
    })
}

/// Returns the per-register byte stride in JDK 17's `BufferLayout` for a given storage class.
#[must_use]
pub(crate) fn jdk17_storage_class_stride(storage_class: usize) -> i64 {
    match storage_class {
        0 => 8,  // INTEGER (64-bit)
        _ => 16, // VECTOR (128-bit) / X87 / extended
    }
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableInvoker.generateAdapter(Ljdk/internal/foreign/abi/ABIDescriptor;Ljdk/internal/foreign/abi/BufferLayout;)J",
    Equal(JAVA_17)
)]
pub fn generate_adapter<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let layout_ref = parameters.pop_reference()?;
    let abi_ref = parameters.pop_reference()?;
    let abi_obj =
        abi_ref.ok_or_else(|| InternalError("ProgrammableInvoker abi is null".to_string()))?;
    let layout_obj = layout_ref
        .ok_or_else(|| InternalError("ProgrammableInvoker layout is null".to_string()))?;

    let adapter = ProgrammableAdapter {
        abi: decode_jdk17_abi(&abi_obj)?,
        layout: decode_jdk17_buffer_layout(&layout_obj)?,
    };
    let handle = NEXT_ADAPTER_HANDLE.fetch_add(1, Ordering::Relaxed);
    let vm = thread.vm()?;
    adapters(vm.as_ref())?
        .adapters
        .write()
        .insert(handle, adapter);
    Ok(Some(Value::Long(handle)))
}

fn write_downcall_outputs(
    adapter: &ProgrammableAdapter,
    native_mem: &ristretto_types::NativeMemory,
    buff_addr: i64,
    frame: &DowncallFrame,
) -> Result<()> {
    for (class_idx, storages) in adapter.abi.output_storage.iter().enumerate() {
        let Some(&base_off) = adapter.layout.output_type_offsets.get(class_idx) else {
            continue;
        };
        let stride = jdk17_storage_class_stride(class_idx);
        for (reg_pos, storage) in storages.iter().enumerate() {
            let cell_addr = buff_addr + base_off + i64::try_from(reg_pos)? * stride;
            match storage.storage_type {
                0 => {
                    if let Some(slot) = map_out_gpr_slot(storage.index)
                        && let Some(&gpr) = frame.gpr_out.get(slot)
                    {
                        foreign_memory::write_i64(native_mem, cell_addr, gpr.cast_signed())?;
                    }
                }
                1 => {
                    if let Ok(idx) = usize::try_from(storage.index)
                        && let Some(vec_slot) = frame.vec_out.get(idx)
                    {
                        foreign_memory::write_bytes(native_mem, cell_addr, vec_slot)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableInvoker.invokeNative(JJ)V",
    Equal(JAVA_17)
)]
pub fn invoke_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buff_addr = parameters.pop_long()?;
    let adapter_handle = parameters.pop_long()?;

    let vm = thread.vm()?;
    let adapter = adapters(vm.as_ref())?
        .adapters
        .read()
        .get(&adapter_handle)
        .cloned()
        .ok_or_else(|| {
            InternalError(format!(
                "invalid ProgrammableInvoker adapter handle: {adapter_handle}"
            ))
        })?;
    let native_mem = vm.native_memory();

    let target =
        foreign_memory::read_i64(native_mem, buff_addr + adapter.layout.arguments_next_pc)?
            .unwrap_or(0);
    let stack_args_bytes_raw =
        foreign_memory::read_i64(native_mem, buff_addr + adapter.layout.stack_args_bytes)?
            .unwrap_or(0);
    let stack_args_ptr_raw =
        foreign_memory::read_i64(native_mem, buff_addr + adapter.layout.stack_args)?.unwrap_or(0);

    let mut frame = DowncallFrame {
        target: target.cast_unsigned(),
        ..DowncallFrame::default()
    };

    // Read input registers from the Java-populated BufferLayout buffer.
    let mut vec_count = 0u64;
    for (class_idx, storages) in adapter.abi.input_storage.iter().enumerate() {
        let Some(&base_off) = adapter.layout.input_type_offsets.get(class_idx) else {
            continue;
        };
        let stride = jdk17_storage_class_stride(class_idx);
        for (reg_pos, storage) in storages.iter().enumerate() {
            let cell_addr = buff_addr + base_off + i64::try_from(reg_pos)? * stride;
            match storage.storage_type {
                0 => {
                    if let Some(slot) = map_in_gpr_slot(storage.index)
                        && let Some(gpr) = frame.gpr_in.get_mut(slot)
                    {
                        *gpr = foreign_memory::read_i64(native_mem, cell_addr)?
                            .unwrap_or(0)
                            .cast_unsigned();
                    }
                }
                1 => {
                    if let Ok(idx) = usize::try_from(storage.index)
                        && let Some(vec_slot) = frame.vec_in.get_mut(idx)
                    {
                        let bytes = foreign_memory::read_bytes(native_mem, cell_addr, 16)?;
                        if let Some(src) = bytes.get(..16) {
                            vec_slot.copy_from_slice(src);
                        }
                        vec_count = vec_count.max((idx as u64) + 1);
                    }
                }
                _ => {}
            }
        }
    }
    frame.extra = vec_count;

    // Prepare stack arguments (including Win64 shadow space if applicable).
    let shadow = usize::try_from(adapter.abi.shadow_space.max(0)).unwrap_or(0);
    let stack_len = usize::try_from(stack_args_bytes_raw.max(0)).unwrap_or(0);
    let total_stack = (shadow + stack_len).div_ceil(16) * 16;
    let mut stack_buf = vec![0u8; total_stack];
    if stack_len > 0 && stack_args_ptr_raw != 0 {
        let src_bytes = foreign_memory::read_bytes(native_mem, stack_args_ptr_raw, stack_len)?;
        if let Some(dst) = stack_buf.get_mut(shadow..shadow + src_bytes.len()) {
            dst.copy_from_slice(&src_bytes);
        }
    }
    if total_stack > 0 {
        frame.stack_args_ptr = stack_buf.as_ptr();
        frame.stack_args_len = total_stack;
    }

    invoke_raw_downcall(&thread, &mut frame, true, 0, 0)?;
    write_downcall_outputs(&adapter, native_mem, buff_addr, &frame)?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableInvoker.registerNatives()V",
    Equal(JAVA_17)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_generate_adapter_rejects_null() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = generate_adapter(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_invoke_native_rejects_unknown_handle() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = invoke_native(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
