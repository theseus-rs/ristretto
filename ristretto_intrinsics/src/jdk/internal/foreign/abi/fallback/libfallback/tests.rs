use super::ffi_types::{RawFfiType, write_usize_to_mem};
use super::*;

#[tokio::test]
async fn test_type_descriptors_and_sizes() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    assert_eq!(
        init(Arc::clone(&thread), Parameters::default())?,
        Some(Value::from(FFM_SUPPORTED))
    );
    assert_eq!(
        sizeof_cif(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Long(SIZEOF_CIF))
    );
    assert_eq!(
        ffi_default_abi(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Int(FFI_DEFAULT_ABI))
    );
    assert_eq!(
        ffi_type_struct(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Int(i32::from(FFI_TYPE_STRUCT_TAG)))
    );
    assert_eq!(
        ffi_sizeof_short(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Int(2))
    );
    assert_eq!(
        ffi_sizeof_int(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Int(4))
    );
    assert!(
        ffi_sizeof_long(Arc::clone(&thread), Parameters::default())?
            .expect("long")
            .as_i32()?
            >= 4
    );
    assert!(
        ffi_sizeof_wchar(Arc::clone(&thread), Parameters::default())?
            .expect("wchar")
            .as_i32()?
            >= 2
    );
    assert_eq!(
        alignof_long_long(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Int(8))
    );
    assert_eq!(
        alignof_double(Arc::clone(&thread), Parameters::default())?,
        Some(Value::Int(8))
    );

    for type_fn in [
        ffi_type_void::<_>,
        ffi_type_uint_8::<_>,
        ffi_type_sint_8::<_>,
        ffi_type_uint_16::<_>,
        ffi_type_sint_16::<_>,
        ffi_type_uint_32::<_>,
        ffi_type_sint_32::<_>,
        ffi_type_uint_64::<_>,
        ffi_type_sint_64::<_>,
        ffi_type_float::<_>,
        ffi_type_double::<_>,
        ffi_type_pointer::<_>,
    ] {
        let addr = type_fn(Arc::clone(&thread), Parameters::default())?
            .expect("ffi_type")
            .as_i64()?;
        assert_ne!(addr, 0);
    }
    Ok(())
}

#[tokio::test]
async fn test_struct_offsets_and_prep_cif() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let mem = vm.native_memory();
    let ptr_size = i64::try_from(size_of::<usize>())?;
    let align_off = ptr_size;
    let tag_off = align_off + 2;
    let elems_off = i64::try_from(std::mem::offset_of!(RawFfiType, elements))?;

    let elems_addr = mem.allocate(32).expect("elements");
    write_usize_to_mem(
        mem,
        elems_addr,
        usize::try_from(static_ffi_type_addr(&FFI_TYPE_SINT8_DESC))?,
    );
    write_usize_to_mem(
        mem,
        elems_addr + ptr_size,
        usize::try_from(static_ffi_type_addr(&FFI_TYPE_SINT64_DESC))?,
    );
    write_usize_to_mem(mem, elems_addr + 2 * ptr_size, 0);

    let struct_type_addr = mem.allocate(32).expect("struct type");
    mem.write_i16(
        struct_type_addr + tag_off,
        FFI_TYPE_STRUCT_TAG.cast_signed(),
    );
    write_usize_to_mem(
        mem,
        struct_type_addr + elems_off,
        usize::try_from(elems_addr)?,
    );

    let offsets_addr = mem.allocate(16).expect("offsets");
    let status = ffi_get_struct_offsets(
        Arc::clone(&thread),
        Parameters::new(vec![
            Value::Int(FFI_DEFAULT_ABI),
            Value::Long(struct_type_addr),
            Value::Long(offsets_addr),
        ]),
    )?;
    assert_eq!(status, Some(Value::Int(FFI_OK)));
    assert_eq!(read_usize_from_mem(mem, offsets_addr), Some(0));
    assert_eq!(read_usize_from_mem(mem, offsets_addr + ptr_size), Some(8));
    assert_eq!(read_usize_from_mem(mem, struct_type_addr), Some(16));
    assert_eq!(mem.read_i16(struct_type_addr + align_off), Some(8));

    let cif_addr = mem.allocate(64).expect("cif");
    let status = ffi_prep_cif(
        Arc::clone(&thread),
        Parameters::new(vec![
            Value::Long(cif_addr),
            Value::Int(FFI_DEFAULT_ABI),
            Value::Int(0),
            Value::Long(static_ffi_type_addr(&FFI_TYPE_SINT32_DESC)),
            Value::Long(0),
        ]),
    )?;
    assert_eq!(status, Some(Value::Int(FFI_OK)));

    let var_status = ffi_prep_cif_var(
        Arc::clone(&thread),
        Parameters::new(vec![
            Value::Long(cif_addr),
            Value::Int(FFI_DEFAULT_ABI),
            Value::Int(0),
            Value::Int(0),
            Value::Long(static_ffi_type_addr(&FFI_TYPE_VOID_DESC)),
            Value::Long(0),
        ]),
    )?;
    assert_eq!(var_status, Some(Value::Int(FFI_OK)));

    assert_eq!(
        free_closure(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)])
        )?,
        None
    );
    Ok(())
}

#[tokio::test]
async fn test_do_downcall_rejects_unprepared_cif() -> Result<()> {
    let (_vm, thread) = crate::test::java21_thread().await?;
    let result = do_downcall_0(
        thread,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
            Value::Int(0),
        ]),
    );
    assert!(result.is_err());

    let (_vm25, thread25) = crate::test::thread().await?;
    let result25 = do_downcall_1(
        thread25,
        Parameters::new(vec![
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
            Value::Long(0),
            Value::Object(None),
            Value::Long(0),
            Value::Int(0),
            Value::Object(None),
            Value::Int(0),
        ]),
    );
    assert!(result25.is_err());
    Ok(())
}

#[tokio::test]
async fn test_prep_cif_and_struct_offsets_errors() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let mem = vm.native_memory();
    let cif_addr = mem.allocate(64).expect("cif");
    let atypes = mem.allocate(16).expect("atypes");
    let void_ptr = static_ffi_type_addr(&FFI_TYPE_VOID_DESC);

    let offsets_cases = [(99, 0, FFI_BAD_ABI), (FFI_DEFAULT_ABI, 0, FFI_BAD_TYPEDEF)];
    for (abi, ty, expected) in offsets_cases {
        assert_eq!(
            ffi_get_struct_offsets(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(abi), Value::Long(ty), Value::Long(0)]),
            )?,
            Some(Value::Int(expected))
        );
    }

    write_usize_to_mem(mem, atypes, 0);
    let cif_cases = [
        (1, 99, 0, 0, 0, FFI_BAD_ABI),
        (0, FFI_DEFAULT_ABI, 0, 0, 0, FFI_BAD_TYPEDEF),
        (cif_addr, FFI_DEFAULT_ABI, 0, 0, 0, FFI_BAD_TYPEDEF),
        (cif_addr, FFI_DEFAULT_ABI, 1, void_ptr, 0, FFI_BAD_TYPEDEF),
        (
            cif_addr,
            FFI_DEFAULT_ABI,
            1,
            void_ptr,
            atypes,
            FFI_BAD_TYPEDEF,
        ),
    ];
    for (cif, abi, nargs, rtype, aty, expected) in cif_cases {
        assert_eq!(
            ffi_prep_cif(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Long(cif),
                    Value::Int(abi),
                    Value::Int(nargs),
                    Value::Long(rtype),
                    Value::Long(aty),
                ]),
            )?,
            Some(Value::Int(expected))
        );
    }
    mem.free(atypes);
    mem.free(cif_addr);
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_create_closure_and_do_downcall_1_heap_bases() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let mem = vm.native_memory();
    let ptr_size = i64::try_from(size_of::<usize>())?;
    let cif_addr = mem.allocate(64).expect("cif");
    let atypes = mem.allocate(16).expect("atypes");
    let void_ptr = static_ffi_type_addr(&FFI_TYPE_VOID_DESC);

    // Prepare valid CIF with 1 arg, test createClosure error & success paths + freeClosure.
    write_usize_to_mem(
        mem,
        atypes,
        usize::try_from(static_ffi_type_addr(&FFI_TYPE_SINT64_DESC))?,
    );
    assert_eq!(
        ffi_prep_cif(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Long(cif_addr),
                Value::Int(FFI_DEFAULT_ABI),
                Value::Int(1),
                Value::Long(void_ptr),
                Value::Long(atypes),
            ]),
        )?,
        Some(Value::Int(FFI_OK))
    );
    let target = thread.object("java/lang/Object", "", &[]).await?;
    let jptrs = Value::new_object(gc, ristretto_classloader::Reference::from(vec![0i64; 3]));
    let bad_jptrs = Value::new_object(gc, ristretto_classloader::Reference::from(vec![0i32; 3]));
    if FFM_SUPPORTED {
        assert_eq!(
            create_closure(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Long(cif_addr),
                    target.clone(),
                    Value::Object(None)
                ])
            )?,
            Some(Value::Int(FFI_BAD_TYPEDEF))
        );
        assert_eq!(
            create_closure(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Long(cif_addr),
                    Value::Object(None),
                    jptrs.clone()
                ])
            )?,
            Some(Value::Int(FFI_BAD_TYPEDEF))
        );
        assert_eq!(
            create_closure(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(9999), target.clone(), jptrs.clone()])
            )?,
            Some(Value::Int(FFI_BAD_TYPEDEF))
        );
        assert!(
            create_closure(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(cif_addr), target.clone(), bad_jptrs])
            )
            .is_err()
        );
        assert_eq!(
            create_closure(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(cif_addr), target, jptrs.clone()])
            )?,
            Some(Value::Int(FFI_OK))
        );
        let code_addr = *jptrs.as_long_vec_ref()?.first().expect("code addr");
        assert_ne!(code_addr, 0);
        free_closure(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Long(code_addr), Value::Long(0)]),
        )?;
    } else {
        let _ = bad_jptrs;
        assert_eq!(
            create_closure(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(cif_addr), target, jptrs])
            )?,
            Some(Value::Int(FFI_BAD_ABI))
        );
    }

    // do_downcall_1 with non-zero captured_state_mask and heap_bases array.
    let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
    let byte_arr = Value::new_object(gc, ristretto_classloader::Reference::from(vec![0i8; 8]));
    let bases = Value::new_object(
        gc,
        ristretto_classloader::Reference::try_from((obj_arr_cls, vec![byte_arr]))?,
    );
    let cap_buf = mem.allocate(16).expect("cap");
    let _ = do_downcall_1(
        thread,
        Parameters::new(vec![
            Value::Long(cif_addr),
            Value::Long(0), // null fn_addr fails after resolving heap bases + cap state
            Value::Long(0),
            Value::Long(atypes + ptr_size),
            Value::Object(None),
            Value::Long(cap_buf),
            Value::Int(4),
            bases,
            Value::Int(1),
        ]),
    );
    mem.free(cap_buf);
    mem.free(atypes);
    mem.free(cif_addr);
    Ok(())
}
