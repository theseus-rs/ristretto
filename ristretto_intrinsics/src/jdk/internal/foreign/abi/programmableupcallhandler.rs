//! JDK 17 incubating `jdk.internal.foreign.abi.ProgrammableUpcallHandler` intrinsics backed by
//! Ristretto's native upcall trampoline engine.

#[cfg(not(target_family = "wasm"))]
use crate::jdk::internal::foreign::abi::native_call::{
    UpcallCallback, UpcallFrame, block_on_upcall, invoke_upcall_static, map_in_gpr_slot,
    map_out_gpr_slot, register_upcall_stub,
};
use crate::jdk::internal::foreign::abi::native_call::{UpcallStubSpec, create_upcall_linker_stub};
use crate::jdk::internal::foreign::abi::nativeentrypoint::{
    VMStorageDescriptor, decode_method_type,
};
#[cfg(not(target_family = "wasm"))]
use crate::jdk::internal::foreign::abi::programmableinvoker::jdk17_storage_class_stride;
use crate::jdk::internal::foreign::abi::programmableinvoker::{
    Jdk17VMStorage, decode_jdk17_abi, decode_jdk17_buffer_layout, decode_jdk17_vm_storage,
};
use crate::native_library::FFM_SUPPORTED;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

fn convert_jdk17_storage(storage: Jdk17VMStorage) -> VMStorageDescriptor {
    #[cfg(target_arch = "aarch64")]
    const STACK_TYPE: i32 = 2;
    #[cfg(target_arch = "x86_64")]
    const STACK_TYPE: i32 = 3;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    const STACK_TYPE: i32 = 2;

    // On JDK 17, stack VMStorage.index is an 8-byte slot index rather than a byte offset.
    let index_or_offset = if storage.storage_type == STACK_TYPE {
        storage.index.saturating_mul(8)
    } else {
        storage.index
    };
    #[expect(clippy::cast_possible_truncation)]
    VMStorageDescriptor {
        storage_type: storage.storage_type as i8,
        segment_mask_or_size: 8,
        index_or_offset,
    }
}

fn decode_jdk17_storage_array(value: &Value) -> Result<Vec<VMStorageDescriptor>> {
    let (_, elements) = value.as_class_vec_ref()?;
    elements
        .iter()
        .map(|el| Ok(convert_jdk17_storage(decode_jdk17_vm_storage(el)?)))
        .collect()
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableUpcallHandler.allocateOptimizedUpcallStub(Ljava/lang/invoke/MethodHandle;Ljdk/internal/foreign/abi/ABIDescriptor;Ljdk/internal/foreign/abi/ProgrammableUpcallHandler$CallRegs;)J",
    Equal(JAVA_17)
)]
pub fn allocate_optimized_upcall_stub<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let call_regs_ref = parameters.pop_reference()?;
    let abi_ref = parameters.pop_reference()?;
    let mh_ref = parameters.pop_reference()?;

    let mh_obj = mh_ref.ok_or_else(|| InternalError("JDK 17 upcall MH is null".to_string()))?;
    let abi_obj = abi_ref.ok_or_else(|| InternalError("JDK 17 upcall ABI is null".to_string()))?;
    let call_regs_obj =
        call_regs_ref.ok_or_else(|| InternalError("JDK 17 upcall CallRegs is null".to_string()))?;

    let target_type_val = mh_obj.as_object_view()?.value("type")?;
    let Value::Object(Some(target_type_gc)) = target_type_val else {
        return Err(InternalError(
            "JDK 17 upcall MH has null MethodType".to_string(),
        ));
    };
    let target_type = decode_method_type(&target_type_gc)?;
    let abi = decode_jdk17_abi(&abi_obj)?;

    let (arg_regs_val, ret_regs_val) = {
        let call_regs = call_regs_obj.as_object_view()?;
        (call_regs.value("argRegs")?, call_regs.value("retRegs")?)
    };
    let arg_regs = decode_jdk17_storage_array(&arg_regs_val)?;
    let ret_regs = decode_jdk17_storage_array(&ret_regs_val)?;

    let code_addr = create_upcall_linker_stub(
        &thread,
        UpcallStubSpec {
            target_mh: Value::Object(Some(mh_obj)),
            target_type,
            arg_regs,
            ret_regs,
            shadow_space: usize::try_from(abi.shadow_space)?,
            needs_return_buffer: false,
            return_buffer_size: 0,
        },
    )?;
    Ok(Some(Value::Long(code_addr)))
}

#[cfg(not(target_family = "wasm"))]
fn copy_upcall_inputs_to_buffer(
    abi: &crate::jdk::internal::foreign::abi::programmableinvoker::Jdk17AbiDescriptor,
    layout: &crate::jdk::internal::foreign::abi::programmableinvoker::Jdk17BufferLayout,
    frame: &UpcallFrame,
    buffer: &mut [u8],
) {
    let stack_off = usize::try_from(layout.stack_args.max(0)).unwrap_or(0);
    if let Some(dst) = buffer.get_mut(stack_off..stack_off + 8) {
        let shadow_space = usize::try_from(abi.shadow_space).unwrap_or(0);
        let caller_sp_word = frame
            .caller_sp
            .wrapping_add(shadow_space)
            .expose_provenance() as u64;
        dst.copy_from_slice(&caller_sp_word.to_ne_bytes());
    }
    for (class_idx, storages) in abi.input_storage.iter().enumerate() {
        let Some(&base_off) = layout.input_type_offsets.get(class_idx) else {
            continue;
        };
        let stride = usize::try_from(jdk17_storage_class_stride(class_idx)).unwrap_or(8);
        let base = usize::try_from(base_off.max(0)).unwrap_or(0);
        for (reg_pos, storage) in storages.iter().enumerate() {
            let cell_off = base + reg_pos * stride;
            match storage.storage_type {
                0 => {
                    if let Some(slot) = map_in_gpr_slot(storage.index)
                        && let Some(&gpr) = frame.gpr_in.get(slot)
                        && let Some(dst) = buffer.get_mut(cell_off..cell_off + 8)
                    {
                        dst.copy_from_slice(&gpr.to_ne_bytes());
                    }
                }
                1 => {
                    if let Ok(idx) = usize::try_from(storage.index)
                        && let Some(vec_slot) = frame.vec_in.get(idx)
                        && let Some(dst) = buffer.get_mut(cell_off..cell_off + 16)
                    {
                        dst.copy_from_slice(vec_slot);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn copy_buffer_outputs_to_upcall(
    abi: &crate::jdk::internal::foreign::abi::programmableinvoker::Jdk17AbiDescriptor,
    layout: &crate::jdk::internal::foreign::abi::programmableinvoker::Jdk17BufferLayout,
    buffer: &[u8],
    frame: &mut UpcallFrame,
) {
    for (class_idx, storages) in abi.output_storage.iter().enumerate() {
        let Some(&base_off) = layout.output_type_offsets.get(class_idx) else {
            continue;
        };
        let stride = usize::try_from(jdk17_storage_class_stride(class_idx)).unwrap_or(8);
        let base = usize::try_from(base_off.max(0)).unwrap_or(0);
        for (reg_pos, storage) in storages.iter().enumerate() {
            let cell_off = base + reg_pos * stride;
            match storage.storage_type {
                0 => {
                    if let Some(slot) = map_out_gpr_slot(storage.index)
                        && let Some(gpr) = frame.gpr_out.get_mut(slot)
                        && let Some(src) = buffer.get(cell_off..cell_off + 8)
                        && let Ok(bytes) = <[u8; 8]>::try_from(src)
                    {
                        *gpr = u64::from_ne_bytes(bytes);
                    }
                }
                1 => {
                    if let Ok(idx) = usize::try_from(storage.index)
                        && let Some(vec_slot) = frame.vec_out.get_mut(idx)
                        && let Some(src) = buffer.get(cell_off..cell_off + 16)
                    {
                        vec_slot.copy_from_slice(src);
                    }
                }
                _ => {}
            }
        }
    }
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableUpcallHandler.allocateUpcallStub(Ljava/lang/invoke/MethodHandle;Ljdk/internal/foreign/abi/ABIDescriptor;Ljdk/internal/foreign/abi/BufferLayout;)J",
    Equal(JAVA_17)
)]
pub fn allocate_upcall_stub<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let layout_ref = parameters.pop_reference()?;
    let abi_ref = parameters.pop_reference()?;
    let mh_ref = parameters.pop_reference()?;

    let mh_obj = mh_ref.ok_or_else(|| InternalError("JDK 17 upcall MH is null".to_string()))?;
    let abi_obj = abi_ref.ok_or_else(|| InternalError("JDK 17 upcall ABI is null".to_string()))?;
    let layout_obj = layout_ref
        .ok_or_else(|| InternalError("JDK 17 upcall BufferLayout is null".to_string()))?;

    let abi = decode_jdk17_abi(&abi_obj)?;
    let layout = decode_jdk17_buffer_layout(&layout_obj)?;

    if !FFM_SUPPORTED {
        return Ok(Some(Value::Long(0)));
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let vm = thread.vm()?;
        let vm_key = Arc::as_ptr(&vm).cast::<()>().addr();
        let vm_weak = Arc::downgrade(&vm);
        let stored_handle = tokio::runtime::Handle::try_current().ok();
        let mh_val = Value::Object(Some(mh_obj));

        let callback: Arc<UpcallCallback> = Arc::new(move |frame: &mut UpcallFrame| {
            let Some(vm) = vm_weak.upgrade() else {
                return;
            };
            let buf_size = usize::try_from(layout.size.max(64)).unwrap_or(64);
            let mut buffer = vec![0u8; buf_size];
            copy_upcall_inputs_to_buffer(&abi, &layout, frame, &mut buffer);

            let buff_addr = i64::try_from(buffer.as_mut_ptr().expose_provenance()).unwrap_or(0);
            let invoke_res = block_on_upcall(stored_handle.as_ref(), async {
                invoke_upcall_static::<T>(
                    &vm,
                    vm_key,
                    "jdk/internal/foreign/abi/ProgrammableUpcallHandler",
                    "invoke(Ljava/lang/invoke/MethodHandle;J)V",
                    &[mh_val.clone(), Value::Long(buff_addr)],
                )
                .await
            });
            if let Err(error) = invoke_res {
                tracing::error!("JDK 17 ProgrammableUpcallHandler.invoke failed: {error}");
                return;
            }
            copy_buffer_outputs_to_upcall(&abi, &layout, &buffer, frame);
        });

        let code_addr = register_upcall_stub(vm.as_ref(), callback)?;
        Ok(Some(Value::Long(code_addr)))
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, mh_obj, abi, layout);
        Ok(Some(Value::Long(0)))
    }
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableUpcallHandler.registerNatives()V",
    Equal(JAVA_17)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/ProgrammableUpcallHandler.supportsOptimizedUpcalls()Z",
    Equal(JAVA_17)
)]
pub fn supports_optimized_upcalls<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(FFM_SUPPORTED)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_allocate_optimized_upcall_stub_rejects_null() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = allocate_optimized_upcall_stub(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_allocate_upcall_stub_rejects_null() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = allocate_upcall_stub(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_supports_optimized_upcalls() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = supports_optimized_upcalls(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(FFM_SUPPORTED)));
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
