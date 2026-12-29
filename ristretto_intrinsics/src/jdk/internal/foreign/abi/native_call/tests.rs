use super::*;
use ristretto_classloader::Reference;
use ristretto_types::VM;

#[test]
fn test_encode_and_decode_primitives() -> Result<()> {
    assert_eq!(encode_value_u64(&Value::Int(0), "boolean")?, 0);
    assert_eq!(encode_value_u64(&Value::Int(5), "boolean")?, 1);
    assert_eq!(encode_value_u64(&Value::Int(65), "char")?, 65);
    assert_eq!(encode_value_u64(&Value::Int(-1), "byte")?, u64::MAX);
    assert_eq!(
        encode_value_u64(&Value::Int(-2), "short")?,
        (-2i64).cast_unsigned()
    );
    assert_eq!(encode_value_u64(&Value::Int(7), "int")?, 7);
    assert_eq!(encode_value_u64(&Value::Long(99), "long")?, 99);
    assert_eq!(
        encode_value_u64(&Value::Float(1.5), "float")?,
        u64::from(1.5f32.to_bits())
    );
    assert_eq!(
        encode_value_u64(&Value::Double(2.5), "double")?,
        2.5f64.to_bits()
    );
    assert!(encode_value_u64(&Value::Object(None), "long").is_err());

    let float_vec = encode_value_vec16(&Value::Float(1.5), "float")?;
    assert_eq!(
        decode_value_from_vec16(&float_vec, "float")?,
        Some(Value::Float(1.5))
    );
    let double_vec = encode_value_vec16(&Value::Double(2.5), "double")?;
    assert_eq!(
        decode_value_from_vec16(&double_vec, "double")?,
        Some(Value::Double(2.5))
    );
    let int_vec = encode_value_vec16(&Value::Int(11), "int")?;
    assert_eq!(
        decode_value_from_vec16(&int_vec, "int")?,
        Some(Value::Int(11))
    );
    let long_vec = encode_value_vec16(&Value::Long(22), "long")?;
    assert_eq!(
        decode_value_from_vec16(&long_vec, "long")?,
        Some(Value::Long(22))
    );
    assert_eq!(decode_value_from_vec16(&long_vec, "void")?, None);
    assert!(encode_value_vec16(&Value::Object(None), "double").is_err());

    assert_eq!(decode_value_from_u64(0, "void")?, None);
    assert_eq!(decode_value_from_u64(1, "boolean")?, Some(Value::Int(1)));
    assert_eq!(decode_value_from_u64(0xFF, "byte")?, Some(Value::Int(-1)));
    assert_eq!(
        decode_value_from_u64(0xFFFF, "short")?,
        Some(Value::Int(-1))
    );
    assert_eq!(decode_value_from_u64(66, "char")?, Some(Value::Int(66)));
    assert_eq!(decode_value_from_u64(123, "int")?, Some(Value::Int(123)));
    assert_eq!(decode_value_from_u64(456, "long")?, Some(Value::Long(456)));
    assert_eq!(
        decode_value_from_u64(u64::from(1.25f32.to_bits()), "float")?,
        Some(Value::Float(1.25))
    );
    assert_eq!(
        decode_value_from_u64(4.5f64.to_bits(), "double")?,
        Some(Value::Double(4.5))
    );
    assert!(decode_value_from_u64(0, "Object").is_err());
    assert_eq!(map_in_gpr_slot(-1), None);
    assert_eq!(map_in_gpr_slot(99), None);
    assert_eq!(map_out_gpr_slot(-1), None);
    assert_eq!(map_out_gpr_slot(99), None);
    Ok(())
}

#[tokio::test]
async fn test_resolve_heap_or_native_address() -> Result<()> {
    let (vm, _thread) = crate::test::thread().await?;
    assert_eq!(
        resolve_heap_or_native_address(&Value::Object(None), 1234)?,
        1234
    );
    assert!(resolve_heap_or_native_address(&Value::Int(1), 0).is_err());

    let bytes = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i8, 2, 3, 4]));
    let base_addr = resolve_heap_or_native_address(&bytes, 0)?;
    let offset_addr = resolve_heap_or_native_address(&bytes, 2)?;
    assert_eq!(offset_addr, base_addr + 2);
    assert!(resolve_heap_or_native_address(&bytes, 5).is_err());
    assert!(resolve_heap_or_native_address(&bytes, -1).is_err());
    Ok(())
}

#[cfg(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod native_tests {
    use super::super::*;
    use crate::jdk::internal::foreign::abi::nativeentrypoint::{
        AbiDescriptor, DowncallStub, MethodTypeDescriptor, VMStorageDescriptor,
    };
    use ristretto_classloader::Reference;
    use ristretto_types::VM;

    extern "C" fn noop_target() {}

    extern "C" fn return_int_42() -> i64 {
        42
    }

    extern "C" fn return_double_half() -> f64 {
        3.5
    }

    fn fn_addr_i64(ptr: *const ()) -> Result<i64> {
        Ok(i64::try_from(ptr.addr())?)
    }

    fn empty_abi() -> AbiDescriptor {
        let zero = VMStorageDescriptor {
            storage_type: 0,
            segment_mask_or_size: 0,
            index_or_offset: 0,
        };
        AbiDescriptor {
            architecture: "host".to_string(),
            input_storage: Vec::new(),
            output_storage: Vec::new(),
            volatile_storage: Vec::new(),
            stack_alignment: 16,
            shadow_space: 0,
            scratch1: zero,
            scratch2: zero,
            target_addr_storage: None,
            ret_buf_addr_storage: None,
            captured_state_storage: None,
        }
    }

    const fn storage(
        storage_type: i8,
        index_or_offset: i32,
        segment_mask_or_size: i16,
    ) -> VMStorageDescriptor {
        VMStorageDescriptor {
            storage_type,
            segment_mask_or_size,
            index_or_offset,
        }
    }

    const fn first_in_gpr_index() -> i32 {
        #[cfg(target_arch = "aarch64")]
        {
            0
        }
        #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
        {
            7
        }
        #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
        {
            1
        }
    }

    const fn first_out_gpr_index() -> i32 {
        0
    }

    #[tokio::test]
    async fn test_downcall_capture_state_and_raw_invoke() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        assert_eq!(downcall::capture_call_state_raw(0), (0, 0, 0));
        let _ = downcall::capture_call_state_raw(1);
        let _ = downcall::capture_call_state_raw(capture_mask::ERRNO);

        let native_mem = vm.native_memory();
        let buf_addr = native_mem.allocate(16).expect("allocate buffer");
        downcall::write_captured_call_state(native_mem, 0, buf_addr, (1, 2, 3))?;
        downcall::write_captured_call_state(native_mem, capture_mask::ERRNO, 0, (1, 2, 3))?;
        downcall::write_captured_call_state(native_mem, 0x100, buf_addr, (1, 2, 3))?;
        downcall::write_captured_call_state(native_mem, capture_mask::ERRNO, buf_addr, (1, 2, 17))?;

        let mut null_frame = DowncallFrame::default();
        assert!(invoke_raw_downcall(&thread, &mut null_frame, false, 0, 0).is_err());

        let target = u64::try_from((noop_target as *const ()).addr())?;
        for needs_transition in [false, true] {
            let mut frame = DowncallFrame {
                target,
                ..Default::default()
            };
            invoke_raw_downcall(
                &thread,
                &mut frame,
                needs_transition,
                capture_mask::ERRNO,
                buf_addr,
            )?;
        }

        native_mem.free(buf_addr);
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_downcall_argument_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let (int_type, vec_type, stack_type, placeholder_type) = storage_classes_for_host();
        let noop_addr = fn_addr_i64(noop_target as *const ())?;
        let target_ph = storage(placeholder_type, stub_locations::TARGET_ADDRESS, 0);

        let mismatch_stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["long".to_string()],
                return_type: "void".to_string(),
            },
            abi: empty_abi(),
            argument_moves: vec![Some(target_ph)],
            return_moves: Vec::new(),
            needs_return_buffer: false,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert!(invoke_downcall(&thread, &mismatch_stub, &[]).is_err());

        let invalid_moves = [
            (storage(placeholder_type, 99, 0), Value::Long(0), "long"),
            (storage(int_type, 99, 0), Value::Long(0), "long"),
            (storage(vec_type, -1, 0), Value::Double(1.0), "double"),
            (storage(vec_type, 99, 0), Value::Double(1.0), "double"),
            (storage(stack_type, -8, 8), Value::Long(0), "long"),
            (storage(99, 0, 8), Value::Long(0), "long"),
        ];
        for (bad_storage, bad_arg, param_ty) in invalid_moves {
            let stub = DowncallStub {
                method_type: MethodTypeDescriptor {
                    parameters: vec!["long".to_string(), param_ty.to_string()],
                    return_type: "void".to_string(),
                },
                abi: empty_abi(),
                argument_moves: vec![Some(target_ph), Some(bad_storage)],
                return_moves: Vec::new(),
                needs_return_buffer: false,
                captured_state_mask: 0,
                needs_transition: false,
            };
            assert!(invoke_downcall(&thread, &stub, &[Value::Long(noop_addr), bad_arg]).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_downcall_full_argument_marshaling() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let (int_type, vec_type, stack_type, placeholder_type) = storage_classes_for_host();
        let noop_addr = fn_addr_i64(noop_target as *const ())?;
        let target_ph = storage(placeholder_type, stub_locations::TARGET_ADDRESS, 0);

        let cap_addr = vm
            .native_memory()
            .allocate(16)
            .expect("allocate capture buffer");
        let bytes = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i8, 2, 3, 4]));
        let full_stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec![
                    "long".to_string(),
                    "long".to_string(),
                    "long".to_string(),
                    "java.lang.Object".to_string(),
                    "long".to_string(),
                    "double".to_string(),
                    "long".to_string(),
                    "int".to_string(),
                ],
                return_type: "void".to_string(),
            },
            abi: empty_abi(),
            argument_moves: vec![
                Some(target_ph),
                Some(storage(
                    placeholder_type,
                    stub_locations::CAPTURED_STATE_BUFFER,
                    0,
                )),
                None,
                Some(storage(int_type, first_in_gpr_index(), 8)),
                None,
                Some(storage(vec_type, 0, 8)),
                Some(storage(stack_type, 0, 0)),
                Some(storage(stack_type, 8, 4)),
            ],
            return_moves: vec![None],
            needs_return_buffer: false,
            captured_state_mask: capture_mask::ERRNO,
            needs_transition: false,
        };
        let result = invoke_downcall(
            &thread,
            &full_stub,
            &[
                Value::Long(noop_addr),
                Value::Long(cap_addr),
                Value::Long(0),
                bytes,
                Value::Long(1),
                Value::Double(1.25),
                Value::Long(9),
                Value::Int(5),
            ],
        )?;
        assert_eq!(result, None);
        vm.native_memory().free(cap_addr);
        Ok(())
    }

    #[tokio::test]
    async fn test_invoke_downcall_return_modes_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let (int_type, vec_type, _stack_type, placeholder_type) = storage_classes_for_host();
        let target_ph = storage(placeholder_type, stub_locations::TARGET_ADDRESS, 0);
        let ret_buf_ph = storage(placeholder_type, stub_locations::RETURN_BUFFER, 0);
        let int_addr = fn_addr_i64(return_int_42 as *const ())?;
        let dbl_addr = fn_addr_i64(return_double_half as *const ())?;

        let int_stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["long".to_string()],
                return_type: "long".to_string(),
            },
            abi: empty_abi(),
            argument_moves: vec![Some(target_ph)],
            return_moves: vec![Some(storage(int_type, first_out_gpr_index(), 8))],
            needs_return_buffer: false,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert_eq!(
            invoke_downcall(&thread, &int_stub, &[Value::Long(int_addr)])?,
            Some(Value::Long(42))
        );

        let vec_stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["long".to_string()],
                return_type: "double".to_string(),
            },
            abi: empty_abi(),
            argument_moves: vec![Some(target_ph)],
            return_moves: vec![Some(storage(vec_type, 0, 8))],
            needs_return_buffer: false,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert_eq!(
            invoke_downcall(&thread, &vec_stub, &[Value::Long(dbl_addr)])?,
            Some(Value::Double(3.5))
        );

        let ret_buf_addr = vm
            .native_memory()
            .allocate(32)
            .expect("allocate return buffer");
        let ret_buf_stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["long".to_string(), "long".to_string()],
                return_type: "void".to_string(),
            },
            abi: empty_abi(),
            argument_moves: vec![Some(target_ph), Some(ret_buf_ph)],
            return_moves: vec![
                None,
                Some(storage(int_type, first_out_gpr_index(), 8)),
                Some(storage(vec_type, 0, 8)),
            ],
            needs_return_buffer: true,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert_eq!(
            invoke_downcall(
                &thread,
                &ret_buf_stub,
                &[Value::Long(int_addr), Value::Long(ret_buf_addr)],
            )?,
            None
        );

        for bad_ret in [
            storage(int_type, 99, 8),
            storage(vec_type, -1, 8),
            storage(vec_type, 99, 8),
            storage(99, 0, 8),
        ] {
            for needs_return_buffer in [false, true] {
                let stub = DowncallStub {
                    method_type: MethodTypeDescriptor {
                        parameters: vec!["long".to_string(), "long".to_string()],
                        return_type: "long".to_string(),
                    },
                    abi: empty_abi(),
                    argument_moves: vec![Some(target_ph), Some(ret_buf_ph)],
                    return_moves: vec![Some(bad_ret)],
                    needs_return_buffer,
                    captured_state_mask: 0,
                    needs_transition: false,
                };
                assert!(
                    invoke_downcall(
                        &thread,
                        &stub,
                        &[Value::Long(int_addr), Value::Long(ret_buf_addr)],
                    )
                    .is_err()
                );
            }
        }

        vm.native_memory().free(ret_buf_addr);
        Ok(())
    }

    #[tokio::test]
    async fn test_upcall_registry_dispatch_and_helpers() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        assert!(!free_upcall_stub(vm.as_ref(), 0));
        assert!(!free_upcall_stub(vm.as_ref(), 0x1234));

        let addr1 = register_upcall_stub(vm.as_ref(), std::sync::Arc::new(|_| {}))?;
        assert_ne!(addr1, 0);
        let addr2 = register_upcall_stub(vm.as_ref(), std::sync::Arc::new(|_| {}))?;
        assert_ne!(addr2, 0);
        if let Some(registry) = vm.resource_manager().get::<upcall::UpcallRegistry>() {
            assert!(format!("{registry:?}").contains("UpcallRegistry"));
        }
        assert!(!free_upcall_stub(vm.as_ref(), 0x9999));
        assert!(free_upcall_stub(vm.as_ref(), addr1));
        assert!(!free_upcall_stub(vm.as_ref(), addr1));

        upcall::upcall_dispatch(0, std::ptr::null_mut());
        let mut frame = UpcallFrame {
            caller_sp: std::ptr::null(),
            _pad: 0,
            gpr_in: [0; 10],
            gpr_out: [0; 4],
            vec_in: [[0; 16]; 8],
            vec_out: [[0; 16]; 4],
        };
        upcall::upcall_dispatch(u64::MAX, &raw mut frame);

        assert_eq!(
            upcall::read_upcall_stack_word(std::ptr::null(), 0, "int"),
            0
        );
        let raw: [u8; 8] = 0x0102_0304_0506_0708u64.to_ne_bytes();
        assert_eq!(
            upcall::read_upcall_stack_word(raw.as_ptr(), 0, "byte"),
            u64::from(raw[0])
        );
        assert_eq!(
            upcall::read_upcall_stack_word(raw.as_ptr(), 0, "boolean"),
            u64::from(raw[0])
        );
        assert_eq!(
            upcall::read_upcall_stack_word(raw.as_ptr(), 0, "short"),
            u64::from(u16::from_ne_bytes([raw[0], raw[1]]))
        );
        assert_eq!(
            upcall::read_upcall_stack_word(raw.as_ptr(), 0, "int"),
            u64::from(u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]))
        );
        assert_eq!(
            upcall::read_upcall_stack_word(raw.as_ptr(), 0, "long"),
            0x0102_0304_0506_0708u64
        );

        assert_eq!(block_on_upcall(None, async { 7usize }), 7);
        let foreign_none = std::thread::spawn(|| block_on_upcall(None, async { 11usize }))
            .join()
            .expect("foreign thread panicked");
        assert_eq!(foreign_none, 11);

        let (foreign_mt, in_mt) = std::thread::spawn(|| {
            let mt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build mt runtime");
            let mt_handle = mt.handle().clone();
            let foreign =
                std::thread::spawn(move || block_on_upcall(Some(&mt_handle), async { 19usize }))
                    .join()
                    .expect("foreign mt thread panicked");
            let inside = mt.block_on(async { block_on_upcall(None, async { 23usize }) });
            (foreign, inside)
        })
        .join()
        .expect("mt driver thread panicked");
        assert_eq!(foreign_mt, 19);
        assert_eq!(in_mt, 23);

        Ok(())
    }

    #[test]
    fn test_write_upcall_return_values_modes() {
        let (int_type, vec_type, _, _) = storage_classes_for_host();

        // Direct write_upcall_return_values for both return-buffer (int + vec) and single-reg (int & vec).
        let mut frame = UpcallFrame::default();
        let ret_buf = [0x22u8; 32];
        write_upcall_return_values(
            &mut frame,
            &[
                storage(int_type, first_out_gpr_index(), 8),
                storage(vec_type, 0, 16),
            ],
            "void",
            true,
            &ret_buf,
            None,
        );
        assert_eq!(frame.gpr_out[0], u64::from_ne_bytes([0x22; 8]));
        assert_eq!(frame.vec_out[0], [0x22; 16]);

        let mut single_frame = UpcallFrame::default();
        write_upcall_return_values(
            &mut single_frame,
            &[storage(int_type, first_out_gpr_index(), 8)],
            "long",
            false,
            &[],
            Some(Value::Long(123)),
        );
        assert_eq!(single_frame.gpr_out[0], 123);
        write_upcall_return_values(
            &mut single_frame,
            &[storage(vec_type, 0, 8)],
            "double",
            false,
            &[],
            Some(Value::Double(2.5)),
        );
        assert_eq!(
            single_frame.vec_out[0].get(..8),
            Some(2.5f64.to_bits().to_ne_bytes().as_slice())
        );
    }

    #[tokio::test]
    async fn test_upcall_linker_stub_all_storage_kinds() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let (int_type, vec_type, stack_type, placeholder_type) = storage_classes_for_host();

        // Full create_upcall_linker_stub with all storage kinds invoked via invoke_raw_downcall.
        let stub_addr = create_upcall_linker_stub(
            &thread,
            UpcallStubSpec {
                target_mh: Value::Object(None),
                target_type: MethodTypeDescriptor {
                    parameters: vec![
                        "long".to_string(),
                        "long".to_string(),
                        "long".to_string(),
                        "long".to_string(),
                        "double".to_string(),
                        "double".to_string(),
                        "long".to_string(),
                        "long".to_string(),
                    ],
                    return_type: "void".to_string(),
                },
                arg_regs: vec![
                    storage(placeholder_type, stub_locations::RETURN_BUFFER, 0),
                    storage(placeholder_type, 99, 0),
                    storage(int_type, first_in_gpr_index(), 8),
                    storage(int_type, 99, 8),
                    storage(vec_type, 0, 8),
                    storage(vec_type, 99, 8),
                    storage(stack_type, 0, 8),
                    storage(99, 0, 8),
                ],
                ret_regs: vec![],
                shadow_space: 0,
                needs_return_buffer: true,
                return_buffer_size: 32,
            },
        )?;
        assert_ne!(stub_addr, 0);
        let stack = [0u8; 16];
        let mut call_frame = DowncallFrame {
            target: stub_addr.cast_unsigned(),
            stack_args_ptr: stack.as_ptr(),
            stack_args_len: 16,
            ..Default::default()
        };
        invoke_raw_downcall(&thread, &mut call_frame, false, 0, 0)?;
        assert!(free_upcall_stub(vm.as_ref(), stub_addr));
        Ok(())
    }

    #[tokio::test]
    async fn test_upcall_working_mh_foreign_static_and_vararg_rax() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let (int_type, _vec_type, _stack_type, placeholder_type) = storage_classes_for_host();
        let _ = placeholder_type;

        // Working MethodHandle upcall + foreign-thread invoke_upcall_static.
        let obj_cls =
            ristretto_types::JavaObject::to_object(&thread.class("long").await?, &thread).await?;
        let mh = vm
            .invoke(
                "java.lang.invoke.MethodHandles",
                "identity(Ljava/lang/Class;)Ljava/lang/invoke/MethodHandle;",
                &[obj_cls],
            )
            .await?
            .expect("identity long");
        let ok_stub = create_upcall_linker_stub(
            &thread,
            UpcallStubSpec {
                target_mh: mh,
                target_type: MethodTypeDescriptor {
                    parameters: vec!["long".to_string()],
                    return_type: "long".to_string(),
                },
                arg_regs: vec![storage(int_type, first_in_gpr_index(), 8)],
                ret_regs: vec![storage(int_type, first_out_gpr_index(), 8)],
                shadow_space: 0,
                needs_return_buffer: false,
                return_buffer_size: 0,
            },
        )?;
        let mut ok_frame = DowncallFrame {
            target: ok_stub.cast_unsigned(),
            ..Default::default()
        };
        ok_frame.gpr_in[0] = 77;
        invoke_raw_downcall(&thread, &mut ok_frame, false, 0, 0)?;
        assert_eq!(ok_frame.gpr_out[0], 77);
        assert!(free_upcall_stub(vm.as_ref(), ok_stub));

        // Foreign-thread invoke_upcall_static (no active downcall thread -> attach_foreign_java_thread).
        let vm_key = std::sync::Arc::as_ptr(&vm).cast::<()>().addr();
        let res = invoke_upcall_static::<ristretto_vm::Thread>(
            &vm,
            vm_key,
            "java/lang/Integer",
            "valueOf(I)Ljava/lang/Integer;",
            &[Value::Int(5)],
        )
        .await?;
        assert!(res.is_some());

        // SysV x86_64 explicit rax (index_or_offset == 0) in invoke_downcall.
        #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
        {
            let noop_addr = fn_addr_i64(noop_target as *const ())?;
            let target_ph = storage(placeholder_type, stub_locations::TARGET_ADDRESS, 0);
            let vararg_stub = DowncallStub {
                method_type: MethodTypeDescriptor {
                    parameters: vec!["long".to_string(), "int".to_string()],
                    return_type: "void".to_string(),
                },
                abi: empty_abi(),
                argument_moves: vec![Some(target_ph), Some(storage(int_type, 0, 8))],
                return_moves: Vec::new(),
                needs_return_buffer: false,
                captured_state_mask: 0,
                needs_transition: false,
            };
            invoke_downcall(
                &thread,
                &vararg_stub,
                &[Value::Long(noop_addr), Value::Int(1)],
            )?;
        }
        Ok(())
    }
}
