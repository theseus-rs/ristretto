//! `jdk.internal.foreign.abi.fallback.LibFallback` intrinsics backed directly by Ristretto's
//! native ABI downcall and upcall trampoline engine (no external `libffi` dependency required).

mod downcall;
mod ffi_types;
#[cfg(test)]
mod tests;
#[cfg(not(target_family = "wasm"))]
mod upcall;

#[cfg(not(target_family = "wasm"))]
use crate::jdk::internal::foreign::abi::native_call::register_upcall_stub;
use crate::jdk::internal::foreign::abi::native_call::{
    free_upcall_stub, resolve_heap_or_native_address,
};
use crate::native_library::FFM_SUPPORTED;
use downcall::{FallbackDowncallArgs, execute_fallback_downcall};
pub(in crate::jdk::internal::foreign::abi) use ffi_types::fuzz_ffi_type_decode;
use ffi_types::{
    FFI_BAD_ABI, FFI_BAD_TYPEDEF, FFI_DEFAULT_ABI, FFI_OK, FFI_TYPE_DOUBLE_DESC,
    FFI_TYPE_FLOAT_DESC, FFI_TYPE_POINTER_DESC, FFI_TYPE_SINT8_DESC, FFI_TYPE_SINT16_DESC,
    FFI_TYPE_SINT32_DESC, FFI_TYPE_SINT64_DESC, FFI_TYPE_STRUCT_TAG, FFI_TYPE_UINT8_DESC,
    FFI_TYPE_UINT16_DESC, FFI_TYPE_UINT32_DESC, FFI_TYPE_UINT64_DESC, FFI_TYPE_VOID_DESC,
    PreparedCif, SIZEOF_CIF, cif_registry, compute_and_decode_ffi_type, read_usize_from_mem,
    static_ffi_type_addr,
};
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use upcall::build_fallback_closure_callback;

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.alignof_double()I",
    GreaterThan(JAVA_21)
)]
pub fn alignof_double<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(i32::try_from(align_of::<f64>())?)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.alignof_long_long()I",
    GreaterThan(JAVA_21)
)]
pub fn alignof_long_long<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(i32::try_from(align_of::<i64>())?)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.createClosure(JLjava/lang/Object;[J)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn create_closure<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let jptrs_ref = parameters.pop_reference()?;
    let upcall_target_ref = parameters.pop_reference()?;
    let cif_addr = parameters.pop_long()?;

    if !FFM_SUPPORTED {
        return Ok(Some(Value::Int(FFI_BAD_ABI)));
    }
    let Some(jptrs_obj) = jptrs_ref else {
        return Ok(Some(Value::Int(FFI_BAD_TYPEDEF)));
    };
    let Some(target_obj) = upcall_target_ref else {
        return Ok(Some(Value::Int(FFI_BAD_TYPEDEF)));
    };

    let vm = thread.vm()?;
    let Some(cif) = cif_registry(vm.as_ref())?
        .cifs
        .read()
        .get(&cif_addr)
        .cloned()
    else {
        return Ok(Some(Value::Int(FFI_BAD_TYPEDEF)));
    };

    #[cfg(not(target_family = "wasm"))]
    let code_addr = {
        let callback =
            build_fallback_closure_callback::<T>(&vm, cif, Value::Object(Some(target_obj)));
        register_upcall_stub(vm.as_ref(), callback)?
    };

    #[cfg(target_family = "wasm")]
    let code_addr = {
        let _ = (target_obj, cif);
        0i64
    };

    if code_addr == 0 {
        return Ok(Some(Value::Int(FFI_BAD_ABI)));
    }

    let mut guard = jptrs_obj.as_reference_mut()?;
    let FlatReferenceMut::LongArray(jptrs) = &mut guard else {
        return Err(InternalError(
            "LibFallback.createClosure expected long[] jptrs".to_string(),
        ));
    };
    for slot in jptrs.iter_mut().take(3) {
        *slot = code_addr;
    }

    Ok(Some(Value::Int(FFI_OK)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.doDowncall(JJJJJI)V",
    Equal(JAVA_21)
)]
pub fn do_downcall_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let captured_state_mask = parameters.pop_int()?;
    let captured_state = parameters.pop_long()?;
    let avalues = parameters.pop_long()?;
    let rvalue = parameters.pop_long()?;
    let fn_addr = parameters.pop_long()?;
    let cif_addr = parameters.pop_long()?;

    execute_fallback_downcall(
        &thread,
        &FallbackDowncallArgs {
            cif_addr,
            fn_addr,
            rvalue_addr: rvalue,
            avalues_addr: avalues,
            captured_state_addr: captured_state,
            captured_state_mask,
            heap_bases: None,
        },
    )?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.doDowncall(JJJJLjava/lang/Object;JI[Ljava/lang/Object;I)V",
    GreaterThan(JAVA_21)
)]
pub fn do_downcall_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _num_args = parameters.pop_int()?;
    let heap_bases_val = parameters.pop()?;
    let captured_state_mask = parameters.pop_int()?;
    let captured_state_offset = parameters.pop_long()?;
    let capture_state_heap_base = parameters.pop()?;
    let avalues = parameters.pop_long()?;
    let rvalue = parameters.pop_long()?;
    let fn_addr = parameters.pop_long()?;
    let cif_addr = parameters.pop_long()?;

    let captured_state_addr = if captured_state_mask != 0 {
        resolve_heap_or_native_address(&capture_state_heap_base, captured_state_offset)?
    } else {
        0
    };

    let heap_bases_vec: Option<Vec<Value>> = if heap_bases_val.is_null() {
        None
    } else {
        let (_, elements) = heap_bases_val.as_class_vec_ref()?;
        Some(elements)
    };

    execute_fallback_downcall(
        &thread,
        &FallbackDowncallArgs {
            cif_addr,
            fn_addr,
            rvalue_addr: rvalue,
            avalues_addr: avalues,
            captured_state_addr,
            captured_state_mask,
            heap_bases: heap_bases_vec.as_deref(),
        },
    )?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_default_abi()I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_default_abi<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(FFI_DEFAULT_ABI)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_get_struct_offsets(IJJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_get_struct_offsets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let offsets_ptr = parameters.pop_long()?;
    let type_ptr = parameters.pop_long()?;
    let abi = parameters.pop_int()?;
    if abi != FFI_DEFAULT_ABI {
        return Ok(Some(Value::Int(FFI_BAD_ABI)));
    }
    let vm = thread.vm()?;
    let status = if compute_and_decode_ffi_type(vm.native_memory(), type_ptr, offsets_ptr).is_some()
    {
        FFI_OK
    } else {
        FFI_BAD_TYPEDEF
    };
    Ok(Some(Value::Int(status)))
}

fn prep_cif_common<V: VM + ?Sized>(
    vm: &V,
    cif_addr: i64,
    abi: i32,
    nfixedargs: Option<i32>,
    ntotalargs: i32,
    rtype_ptr: i64,
    atypes_ptr: i64,
) -> Result<i32> {
    if abi != FFI_DEFAULT_ABI {
        return Ok(FFI_BAD_ABI);
    }
    if cif_addr == 0 || ntotalargs < 0 || nfixedargs.is_some_and(|n| !(0..=ntotalargs).contains(&n))
    {
        return Ok(FFI_BAD_TYPEDEF);
    }
    let native_mem = vm.native_memory();
    let Some(rtype) = compute_and_decode_ffi_type(native_mem, rtype_ptr, 0) else {
        return Ok(FFI_BAD_TYPEDEF);
    };
    let ntotal = usize::try_from(ntotalargs)?;
    let nfixed = nfixedargs.map(usize::try_from).transpose()?;
    let ptr_size = i64::try_from(size_of::<usize>())?;
    let mut arg_types = Vec::with_capacity(ntotal);
    for idx in 0..ntotal {
        let Some(elem_type_ptr) =
            read_usize_from_mem(native_mem, atypes_ptr + i64::try_from(idx)? * ptr_size)
        else {
            return Ok(FFI_BAD_TYPEDEF);
        };
        let Some(arg_desc) =
            compute_and_decode_ffi_type(native_mem, i64::try_from(elem_type_ptr)?, 0)
        else {
            return Ok(FFI_BAD_TYPEDEF);
        };
        arg_types.push(arg_desc);
    }
    cif_registry(vm)?.cifs.write().insert(
        cif_addr,
        PreparedCif {
            rtype,
            arg_types,
            nfixedargs: nfixed,
        },
    );
    Ok(FFI_OK)
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_prep_cif(JIIJJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_prep_cif<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let atypes = parameters.pop_long()?;
    let rtype = parameters.pop_long()?;
    let nargs = parameters.pop_int()?;
    let abi = parameters.pop_int()?;
    let cif = parameters.pop_long()?;
    let vm = thread.vm()?;
    let status = prep_cif_common(vm.as_ref(), cif, abi, None, nargs, rtype, atypes)?;
    Ok(Some(Value::Int(status)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_prep_cif_var(JIIIJJ)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_prep_cif_var<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let atypes = parameters.pop_long()?;
    let rtype = parameters.pop_long()?;
    let ntotalargs = parameters.pop_int()?;
    let nfixedargs = parameters.pop_int()?;
    let abi = parameters.pop_int()?;
    let cif = parameters.pop_long()?;
    let vm = thread.vm()?;
    let status = prep_cif_common(
        vm.as_ref(),
        cif,
        abi,
        Some(nfixedargs),
        ntotalargs,
        rtype,
        atypes,
    )?;
    Ok(Some(Value::Int(status)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_sizeof_int()I",
    GreaterThan(JAVA_21)
)]
pub fn ffi_sizeof_int<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    let size = size_of::<libc::c_int>();
    #[cfg(target_family = "wasm")]
    let size = 4usize;
    Ok(Some(Value::Int(i32::try_from(size)?)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_sizeof_long()I",
    GreaterThan(JAVA_21)
)]
pub fn ffi_sizeof_long<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    let size = size_of::<libc::c_long>();
    #[cfg(target_family = "wasm")]
    let size = 4usize;
    Ok(Some(Value::Int(i32::try_from(size)?)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_sizeof_short()I",
    GreaterThan(JAVA_21)
)]
pub fn ffi_sizeof_short<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    let size = size_of::<libc::c_short>();
    #[cfg(target_family = "wasm")]
    let size = 2usize;
    Ok(Some(Value::Int(i32::try_from(size)?)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_sizeof_wchar()I",
    GreaterThan(JAVA_21)
)]
pub fn ffi_sizeof_wchar<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    let size = size_of::<libc::wchar_t>();
    #[cfg(target_family = "wasm")]
    let size = 4usize;
    Ok(Some(Value::Int(i32::try_from(size)?)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_double()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_double<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_DOUBLE_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_float()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_float<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_FLOAT_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_pointer()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_pointer<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_POINTER_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_sint16()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_sint_16<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_SINT16_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_sint32()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_sint_32<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_SINT32_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_sint64()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_sint_64<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_SINT64_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_sint8()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_sint_8<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_SINT8_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_struct()S",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_struct<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(i32::from(FFI_TYPE_STRUCT_TAG))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_uint16()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_uint_16<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_UINT16_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_uint32()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_uint_32<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_UINT32_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_uint64()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_uint_64<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_UINT64_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_uint8()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_uint_8<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(
        &FFI_TYPE_UINT8_DESC,
    ))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.ffi_type_void()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn ffi_type_void<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(static_ffi_type_addr(&FFI_TYPE_VOID_DESC))))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.freeClosure(JJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn free_closure<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _global_target = parameters.pop_long()?;
    let closure_address = parameters.pop_long()?;
    if closure_address != 0 {
        let vm = thread.vm()?;
        let _ = free_upcall_stub(vm.as_ref(), closure_address);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.init()Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(FFM_SUPPORTED)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/fallback/LibFallback.sizeofCif()J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn sizeof_cif<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(SIZEOF_CIF)))
}
