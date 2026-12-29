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

    #[test]
    fn test_convert_storage_and_buffer_copies() {
        #[cfg(target_arch = "aarch64")]
        let (stack_ty, in_gpr) = (2, 0);
        #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
        let (stack_ty, in_gpr) = (3, 7);
        #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
        let (stack_ty, in_gpr) = (3, 1);
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        let (stack_ty, in_gpr) = (2, 0);

        let st = convert_jdk17_storage(Jdk17VMStorage {
            storage_type: stack_ty,
            index: 3,
        });
        assert_eq!(st.index_or_offset, 24);
        let reg = convert_jdk17_storage(Jdk17VMStorage {
            storage_type: 0,
            index: in_gpr,
        });
        assert_eq!(reg.index_or_offset, in_gpr);

        #[cfg(not(target_family = "wasm"))]
        {
            use crate::jdk::internal::foreign::abi::programmableinvoker::{
                Jdk17AbiDescriptor, Jdk17BufferLayout,
            };
            let abi = Jdk17AbiDescriptor {
                input_storage: vec![
                    vec![Jdk17VMStorage {
                        storage_type: 0,
                        index: in_gpr,
                    }],
                    vec![Jdk17VMStorage {
                        storage_type: 1,
                        index: 0,
                    }],
                    vec![Jdk17VMStorage {
                        storage_type: 9,
                        index: 0,
                    }],
                    vec![Jdk17VMStorage {
                        storage_type: 0,
                        index: in_gpr,
                    }],
                ],
                output_storage: vec![
                    vec![Jdk17VMStorage {
                        storage_type: 0,
                        index: 0,
                    }],
                    vec![Jdk17VMStorage {
                        storage_type: 1,
                        index: 0,
                    }],
                    vec![Jdk17VMStorage {
                        storage_type: 9,
                        index: 0,
                    }],
                    vec![Jdk17VMStorage {
                        storage_type: 0,
                        index: 0,
                    }],
                ],
                shadow_space: 0,
            };
            let layout = Jdk17BufferLayout {
                size: 128,
                arguments_next_pc: 0,
                stack_args_bytes: 0,
                stack_args: 0,
                input_type_offsets: vec![16, 32, 64],
                output_type_offsets: vec![16, 32, 64],
            };
            let mut frame = UpcallFrame::default();
            frame.gpr_in[0] = 0x1122_3344_5566_7788;
            frame.vec_in[0] = [0xAB; 16];
            let mut buf = vec![0u8; 128];
            copy_upcall_inputs_to_buffer(&abi, &layout, &frame, &mut buf);
            assert_eq!(
                buf.get(16..24),
                Some(0x1122_3344_5566_7788u64.to_ne_bytes().as_slice())
            );
            assert_eq!(buf.get(32..48), Some([0xABu8; 16].as_slice()));

            let mut out_frame = UpcallFrame::default();
            copy_buffer_outputs_to_upcall(&abi, &layout, &buf, &mut out_frame);
            assert_eq!(out_frame.gpr_out[0], 0x1122_3344_5566_7788);
            assert_eq!(out_frame.vec_out[0], [0xAB; 16]);
        }
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_allocate_optimized_and_unoptimized_upcall_stubs() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::{JavaObject, VM};

        let (vm, thread) = crate::test::java17_thread().await?;
        let gc = vm.garbage_collector();

        // Build minimal JDK 17 VMStorage, ABIDescriptor, CallRegs, BufferLayout.
        let vms_cls = thread.class("jdk/internal/foreign/abi/VMStorage").await?;
        let mut s_gpr = Object::new(vms_cls.clone())?;
        s_gpr.set_value("type", Value::Int(0))?;
        s_gpr.set_value("index", Value::Int(0))?;
        let s_gpr_val = Value::from_object(gc, s_gpr);

        let vms_arr_cls = thread
            .class("[Ljdk/internal/foreign/abi/VMStorage;")
            .await?;
        let vms_mat_cls = thread
            .class("[[Ljdk/internal/foreign/abi/VMStorage;")
            .await?;
        let one_row = Value::new_object(
            gc,
            Reference::try_from((vms_arr_cls.clone(), vec![s_gpr_val]))?,
        );
        let empty_row = Value::new_object(gc, Reference::try_from((vms_arr_cls, vec![]))?);
        let matrix = Value::new_object(
            gc,
            Reference::try_from((vms_mat_cls, vec![one_row.clone()]))?,
        );

        let mut abi_obj = Object::new(
            thread
                .class("jdk/internal/foreign/abi/ABIDescriptor")
                .await?,
        )?;
        abi_obj.set_value("inputStorage", matrix.clone())?;
        abi_obj.set_value("outputStorage", matrix)?;
        abi_obj.set_value("shadowSpace", Value::Int(0))?;
        let abi_val = Value::from_object(gc, abi_obj);

        let mut call_regs = Object::new(
            thread
                .class("jdk/internal/foreign/abi/ProgrammableUpcallHandler$CallRegs")
                .await?,
        )?;
        call_regs.set_value("argRegs", empty_row.clone())?;
        call_regs.set_value("retRegs", empty_row)?;
        let call_regs_val = Value::from_object(gc, call_regs);

        // Null MethodType on synthetic MethodHandle -> rejected by allocate_optimized_upcall_stub.
        let mut null_mt_mh = Object::new(thread.class("java/lang/invoke/MethodHandle").await?)?;
        null_mt_mh.set_value("type", Value::Object(None))?;
        let null_mt_val = Value::from_object(gc, null_mt_mh);
        assert!(
            allocate_optimized_upcall_stub(
                thread.clone(),
                Parameters::new(vec![null_mt_val, abi_val.clone(), call_regs_val.clone()])
            )
            .is_err()
        );

        // Valid MethodHandle with MethodType -> allocates optimized stub!
        let class_arr = thread.class("[Ljava/lang/Class;").await?;
        let void_cls = thread.class("void").await?.to_object(&thread).await?;
        let mut mt = Object::new(thread.class("java/lang/invoke/MethodType").await?)?;
        mt.set_value(
            "ptypes",
            Value::new_object(gc, Reference::try_from((class_arr, vec![]))?),
        )?;
        mt.set_value("rtype", void_cls)?;
        let mut valid_mh = Object::new(thread.class("java/lang/invoke/MethodHandle").await?)?;
        valid_mh.set_value("type", Value::from_object(gc, mt))?;
        let valid_mh_val = Value::from_object(gc, valid_mh);

        let layout_cls = vm
            .class_loader()
            .read()
            .await
            .load(ristretto_classfile::JavaStr::try_from_str(
                "jdk/internal/foreign/abi/BufferLayout",
            )?)
            .await?;
        let mut layout = Object::new(layout_cls)?;
        for (field, val) in [
            ("size", 64),
            ("arguments_next_pc", 0),
            ("stack_args_bytes", 0),
            ("stack_args", 0),
        ] {
            layout.set_value(field, Value::Long(val))?;
        }
        let offs = Value::new_object(gc, Reference::from(vec![16i64]));
        layout.set_value("input_type_offsets", offs.clone())?;
        layout.set_value("output_type_offsets", offs)?;
        let layout_val = Value::from_object(gc, layout);

        if FFM_SUPPORTED {
            let opt_addr = allocate_optimized_upcall_stub(
                thread.clone(),
                Parameters::new(vec![valid_mh_val.clone(), abi_val.clone(), call_regs_val]),
            )?
            .expect("opt stub")
            .as_i64()?;
            assert_ne!(opt_addr, 0);
            crate::jdk::internal::foreign::abi::native_call::free_upcall_stub(
                vm.as_ref(),
                opt_addr,
            );

            let unopt_addr = allocate_upcall_stub(
                thread.clone(),
                Parameters::new(vec![valid_mh_val, abi_val, layout_val]),
            )?
            .expect("unopt stub")
            .as_i64()?;
            assert_ne!(unopt_addr, 0);
            let mut down_frame = crate::jdk::internal::foreign::abi::native_call::DowncallFrame {
                target: unopt_addr.cast_unsigned(),
                ..Default::default()
            };
            let _ = crate::jdk::internal::foreign::abi::native_call::invoke_raw_downcall(
                &thread,
                &mut down_frame,
                false,
                0,
                0,
            );
            crate::jdk::internal::foreign::abi::native_call::free_upcall_stub(
                vm.as_ref(),
                unopt_addr,
            );
        } else {
            assert_eq!(
                allocate_optimized_upcall_stub(
                    thread.clone(),
                    Parameters::new(vec![valid_mh_val.clone(), abi_val.clone(), call_regs_val]),
                )?,
                Some(Value::Long(0))
            );
            assert_eq!(
                allocate_upcall_stub(
                    thread,
                    Parameters::new(vec![valid_mh_val, abi_val, layout_val]),
                )?,
                Some(Value::Long(0))
            );
        }
        Ok(())
    }
}
