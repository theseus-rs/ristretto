use super::ffi_types::{FfiTypeDesc, PreparedCif};
#[cfg(any(
    target_arch = "aarch64",
    all(target_arch = "x86_64", target_os = "windows")
))]
use crate::foreign_memory;
use crate::jdk::internal::foreign::abi::native_call::{
    UpcallCallback, UpcallFrame, block_on_upcall, invoke_upcall_static,
};
use ristretto_classloader::Value;
use ristretto_types::Thread;
#[cfg(any(
    target_arch = "aarch64",
    all(target_arch = "x86_64", target_os = "windows")
))]
use ristretto_types::{NativeMemory, VM};
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
fn read_ne_u16_slice(bytes: &[u8]) -> u16 {
    bytes
        .get(..2)
        .and_then(|s| <[u8; 2]>::try_from(s).ok())
        .map_or(0, u16::from_ne_bytes)
}

#[cfg(not(target_family = "wasm"))]
fn read_ne_u32_slice(bytes: &[u8]) -> u32 {
    bytes
        .get(..4)
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map_or(0, u32::from_ne_bytes)
}

#[cfg(not(target_family = "wasm"))]
fn read_ne_u64_slice(bytes: &[u8]) -> u64 {
    bytes
        .get(..8)
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map_or(0, u64::from_ne_bytes)
}

#[cfg(all(not(target_family = "wasm"), target_arch = "aarch64"))]
#[expect(clippy::too_many_lines)]
fn marshal_upcall_args_aarch64(
    cif: &PreparedCif,
    native_mem: &NativeMemory,
    frame: &UpcallFrame,
) -> (Vec<Vec<u8>>, i64) {
    let mut arg_storage = Vec::with_capacity(cif.arg_types.len());
    let mut next_gpr = 0usize;
    let mut next_vec = 0usize;
    let mut stack_off = 0usize;
    let mut indirect_ret_ptr = 0i64;
    let min_struct_stack_align = if cfg!(target_os = "macos") { 1 } else { 8 };

    if let FfiTypeDesc::Struct { size, .. } = &cif.rtype
        && cif.rtype.hfa_info().is_none()
        && *size > 16
    {
        indirect_ret_ptr = frame.gpr_in[8].cast_signed();
    }

    for (arg_idx, arg_ty) in cif.arg_types.iter().enumerate() {
        let is_macos_vararg =
            cfg!(target_os = "macos") && cif.nfixedargs.is_some_and(|fixed| arg_idx >= fixed);
        let bytes: Vec<u8> = match arg_ty {
            FfiTypeDesc::Void => Vec::new(),
            FfiTypeDesc::F32 => {
                if !is_macos_vararg && let Some(vec_slot) = frame.vec_in.get(next_vec) {
                    next_vec += 1;
                    vec_slot[..4].to_vec()
                } else {
                    let align = if cfg!(target_os = "macos") && !is_macos_vararg {
                        4
                    } else {
                        8
                    };
                    stack_off = stack_off.div_ceil(align) * align;
                    let b = read_caller_stack(frame.caller_sp, stack_off, 4);
                    stack_off += align;
                    b
                }
            }
            FfiTypeDesc::F64 => {
                if !is_macos_vararg && let Some(vec_slot) = frame.vec_in.get(next_vec) {
                    next_vec += 1;
                    vec_slot[..8].to_vec()
                } else {
                    stack_off = stack_off.div_ceil(8) * 8;
                    let b = read_caller_stack(frame.caller_sp, stack_off, 8);
                    stack_off += 8;
                    b
                }
            }
            FfiTypeDesc::Struct {
                size, alignment, ..
            } => {
                let struct_align = (*alignment).max(min_struct_stack_align);
                if let Some((is_double, count)) = arg_ty.hfa_info() {
                    if !is_macos_vararg && next_vec + count <= 8 {
                        let elem_size = if is_double { 8 } else { 4 };
                        let mut out = Vec::with_capacity(*size);
                        for vec_slot in frame.vec_in.iter().skip(next_vec).take(count) {
                            if let Some(slice) = vec_slot.get(..elem_size) {
                                out.extend_from_slice(slice);
                            }
                        }
                        next_vec += count;
                        out.resize(*size, 0);
                        out
                    } else {
                        next_vec = 8;
                        stack_off = stack_off.div_ceil(struct_align) * struct_align;
                        let b = read_caller_stack(frame.caller_sp, stack_off, *size);
                        stack_off += *size;
                        b
                    }
                } else if *size <= 16 {
                    let nregs = (*size).div_ceil(8);
                    if !is_macos_vararg && next_gpr + nregs <= 8 {
                        let mut out = Vec::with_capacity(nregs * 8);
                        for &gpr in frame.gpr_in.iter().skip(next_gpr).take(nregs) {
                            out.extend_from_slice(&gpr.to_ne_bytes());
                        }
                        next_gpr += nregs;
                        out.truncate(*size);
                        out
                    } else {
                        next_gpr = 8;
                        stack_off = stack_off.div_ceil(struct_align) * struct_align;
                        let b = read_caller_stack(frame.caller_sp, stack_off, *size);
                        stack_off += *size;
                        b
                    }
                } else {
                    let ptr_addr = if !is_macos_vararg
                        && next_gpr < 8
                        && let Some(&gpr) = frame.gpr_in.get(next_gpr)
                    {
                        next_gpr += 1;
                        gpr.cast_signed()
                    } else {
                        stack_off = stack_off.div_ceil(8) * 8;
                        let b = read_caller_stack(frame.caller_sp, stack_off, 8);
                        stack_off += 8;
                        read_ne_u64_slice(&b).cast_signed()
                    };
                    foreign_memory::read_bytes(native_mem, ptr_addr, *size).unwrap_or_default()
                }
            }
            scalar => {
                let sz = scalar.byte_size().clamp(1, 8);
                if !is_macos_vararg
                    && next_gpr < 8
                    && let Some(&gpr) = frame.gpr_in.get(next_gpr)
                {
                    next_gpr += 1;
                    let raw = gpr.to_ne_bytes();
                    raw.get(..sz).map_or_else(Vec::new, <[u8]>::to_vec)
                } else {
                    let align = if cfg!(target_os = "macos") && !is_macos_vararg {
                        sz
                    } else {
                        8
                    };
                    stack_off = stack_off.div_ceil(align) * align;
                    let b = read_caller_stack(frame.caller_sp, stack_off, sz);
                    stack_off += align;
                    b
                }
            }
        };
        arg_storage.push(bytes);
    }

    (arg_storage, indirect_ret_ptr)
}

#[cfg(all(
    not(target_family = "wasm"),
    target_arch = "x86_64",
    not(target_os = "windows")
))]
fn marshal_upcall_args_sysv(cif: &PreparedCif, frame: &UpcallFrame) -> (Vec<Vec<u8>>, i64) {
    let mut arg_storage = Vec::with_capacity(cif.arg_types.len());
    let mut next_gpr = 0usize;
    let mut next_vec = 0usize;
    let mut stack_off = 0usize;
    let mut indirect_ret_ptr = 0i64;

    if let FfiTypeDesc::Struct { .. } = &cif.rtype
        && cif.rtype.sysv_eightbytes().is_none()
    {
        indirect_ret_ptr = frame.gpr_in[0].cast_signed();
        next_gpr = 1;
    }

    for arg_ty in &cif.arg_types {
        let bytes: Vec<u8> = match arg_ty {
            FfiTypeDesc::Void => Vec::new(),
            FfiTypeDesc::F32 => {
                if let Some(vec_slot) = frame.vec_in.get(next_vec) {
                    next_vec += 1;
                    vec_slot[..4].to_vec()
                } else {
                    let b = read_caller_stack(frame.caller_sp, stack_off, 4);
                    stack_off += 8;
                    b
                }
            }
            FfiTypeDesc::F64 => {
                if let Some(vec_slot) = frame.vec_in.get(next_vec) {
                    next_vec += 1;
                    vec_slot[..8].to_vec()
                } else {
                    let b = read_caller_stack(frame.caller_sp, stack_off, 8);
                    stack_off += 8;
                    b
                }
            }
            FfiTypeDesc::Struct { size, .. } => {
                if let Some(eightbytes) = arg_ty.sysv_eightbytes() {
                    let need_vec = eightbytes.iter().filter(|&&s| s).count();
                    let need_gpr = eightbytes.len() - need_vec;
                    if next_gpr + need_gpr <= 6 && next_vec + need_vec <= 8 {
                        let mut out = Vec::with_capacity(eightbytes.len() * 8);
                        for &is_sse in &eightbytes {
                            if is_sse {
                                if let Some(vec_slot) = frame.vec_in.get(next_vec) {
                                    out.extend_from_slice(&vec_slot[..8]);
                                }
                                next_vec += 1;
                            } else {
                                if let Some(&gpr) = frame.gpr_in.get(next_gpr) {
                                    out.extend_from_slice(&gpr.to_ne_bytes());
                                }
                                next_gpr += 1;
                            }
                        }
                        out.truncate(*size);
                        out
                    } else {
                        let b = read_caller_stack(frame.caller_sp, stack_off, *size);
                        stack_off += (*size).div_ceil(8) * 8;
                        b
                    }
                } else {
                    let b = read_caller_stack(frame.caller_sp, stack_off, *size);
                    stack_off += (*size).div_ceil(8) * 8;
                    b
                }
            }
            scalar => {
                let sz = scalar.byte_size().clamp(1, 8);
                if next_gpr < 6
                    && let Some(&gpr) = frame.gpr_in.get(next_gpr)
                {
                    next_gpr += 1;
                    let raw = gpr.to_ne_bytes();
                    raw.get(..sz).map_or_else(Vec::new, <[u8]>::to_vec)
                } else {
                    let b = read_caller_stack(frame.caller_sp, stack_off, sz);
                    stack_off += 8;
                    b
                }
            }
        };
        arg_storage.push(bytes);
    }

    (arg_storage, indirect_ret_ptr)
}

#[cfg(all(
    not(target_family = "wasm"),
    target_arch = "x86_64",
    target_os = "windows"
))]
fn marshal_upcall_args_win64(
    cif: &PreparedCif,
    native_mem: &NativeMemory,
    frame: &UpcallFrame,
) -> (Vec<Vec<u8>>, i64) {
    let mut arg_storage = Vec::with_capacity(cif.arg_types.len());
    let mut slot = 0usize;
    let mut indirect_ret_ptr = 0i64;

    if let FfiTypeDesc::Struct { size, .. } = &cif.rtype
        && !matches!(*size, 1 | 2 | 4 | 8)
    {
        indirect_ret_ptr = frame.gpr_in[0].cast_signed();
        slot = 1;
    }

    for arg_ty in &cif.arg_types {
        let bytes: Vec<u8> = match arg_ty {
            FfiTypeDesc::Void => Vec::new(),
            FfiTypeDesc::F32 => {
                let b = if let Some(vec_slot) = frame.vec_in.get(slot).filter(|_| slot < 4) {
                    vec_slot[..4].to_vec()
                } else {
                    read_caller_stack(frame.caller_sp, 32 + (slot - 4) * 8, 4)
                };
                slot += 1;
                b
            }
            FfiTypeDesc::F64 => {
                let b = if let Some(vec_slot) = frame.vec_in.get(slot).filter(|_| slot < 4) {
                    vec_slot[..8].to_vec()
                } else {
                    read_caller_stack(frame.caller_sp, 32 + (slot - 4) * 8, 8)
                };
                slot += 1;
                b
            }
            FfiTypeDesc::Struct { size, .. } => {
                let word = if slot < 4
                    && let Some(&gpr) = frame.gpr_in.get(slot)
                {
                    gpr
                } else {
                    let b = read_caller_stack(frame.caller_sp, 32 + (slot - 4) * 8, 8);
                    read_ne_u64_slice(&b)
                };
                slot += 1;
                if matches!(*size, 1 | 2 | 4 | 8) {
                    let raw = word.to_ne_bytes();
                    raw.get(..*size).map_or_else(Vec::new, <[u8]>::to_vec)
                } else {
                    foreign_memory::read_bytes(native_mem, word.cast_signed(), *size)
                        .unwrap_or_default()
                }
            }
            scalar => {
                let sz = scalar.byte_size().clamp(1, 8);
                let word = if slot < 4
                    && let Some(&gpr) = frame.gpr_in.get(slot)
                {
                    gpr
                } else {
                    let b = read_caller_stack(frame.caller_sp, 32 + (slot - 4) * 8, 8);
                    read_ne_u64_slice(&b)
                };
                slot += 1;
                let raw = word.to_ne_bytes();
                raw.get(..sz).map_or_else(Vec::new, <[u8]>::to_vec)
            }
        };
        arg_storage.push(bytes);
    }

    (arg_storage, indirect_ret_ptr)
}

#[cfg(not(target_family = "wasm"))]
fn write_fallback_upcall_struct_return(
    rtype: &FfiTypeDesc,
    size: usize,
    local_ret_buf: &[u8],
    frame: &mut UpcallFrame,
) {
    #[cfg(target_arch = "aarch64")]
    {
        if let Some((is_double, count)) = rtype.hfa_info() {
            let elem_size = if is_double { 8 } else { 4 };
            for (k, vec_slot) in frame.vec_out.iter_mut().take(count).enumerate() {
                let start = k * elem_size;
                if let (Some(dst), Some(src)) = (
                    vec_slot.get_mut(..elem_size),
                    local_ret_buf.get(start..start + elem_size),
                ) {
                    dst.copy_from_slice(src);
                }
            }
        } else {
            let mut w0 = [0u8; 8];
            let n0 = size.min(8);
            if let (Some(dst), Some(src)) = (w0.get_mut(..n0), local_ret_buf.get(..n0)) {
                dst.copy_from_slice(src);
            }
            frame.gpr_out[0] = u64::from_ne_bytes(w0);
            if size > 8 {
                let mut w1 = [0u8; 8];
                let n1 = (size - 8).min(8);
                if let (Some(dst), Some(src)) = (w1.get_mut(..n1), local_ret_buf.get(8..8 + n1)) {
                    dst.copy_from_slice(src);
                }
                frame.gpr_out[1] = u64::from_ne_bytes(w1);
            }
        }
    }
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    {
        if let Some(eightbytes) = rtype.sysv_eightbytes() {
            let mut gpr_idx = 0usize;
            let mut vec_idx = 0usize;
            for (eb_idx, &is_sse) in eightbytes.iter().enumerate() {
                let start = eb_idx * 8;
                let chunk = (size - start).min(8);
                let mut w = [0u8; 8];
                if let (Some(dst), Some(src)) =
                    (w.get_mut(..chunk), local_ret_buf.get(start..start + chunk))
                {
                    dst.copy_from_slice(src);
                }
                if is_sse {
                    if let Some(vec_slot) = frame.vec_out.get_mut(vec_idx) {
                        vec_slot[..8].copy_from_slice(&w);
                    }
                    vec_idx += 1;
                } else {
                    if let Some(gpr) = frame.gpr_out.get_mut(gpr_idx) {
                        *gpr = u64::from_ne_bytes(w);
                    }
                    gpr_idx += 1;
                }
            }
        }
    }
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    {
        let _ = rtype;
        let mut w = [0u8; 8];
        let n = size.min(8);
        if let (Some(dst), Some(src)) = (w.get_mut(..n), local_ret_buf.get(..n)) {
            dst.copy_from_slice(src);
        }
        frame.gpr_out[0] = u64::from_ne_bytes(w);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let _ = (rtype, size, local_ret_buf, frame);
    }
}

#[cfg(not(target_family = "wasm"))]
fn write_fallback_upcall_return(
    rtype: &FfiTypeDesc,
    local_ret_buf: &[u8],
    frame: &mut UpcallFrame,
) {
    match rtype {
        FfiTypeDesc::Void => {}
        FfiTypeDesc::U8 => {
            frame.gpr_out[0] = u64::from(local_ret_buf.first().copied().unwrap_or(0));
        }
        FfiTypeDesc::S8 => {
            let b = local_ret_buf.first().copied().unwrap_or(0).cast_signed();
            frame.gpr_out[0] = i64::from(b).cast_unsigned();
        }
        FfiTypeDesc::U16 => frame.gpr_out[0] = u64::from(read_ne_u16_slice(local_ret_buf)),
        FfiTypeDesc::S16 => {
            frame.gpr_out[0] =
                i64::from(read_ne_u16_slice(local_ret_buf).cast_signed()).cast_unsigned();
        }
        FfiTypeDesc::U32 => frame.gpr_out[0] = u64::from(read_ne_u32_slice(local_ret_buf)),
        FfiTypeDesc::S32 => {
            frame.gpr_out[0] =
                i64::from(read_ne_u32_slice(local_ret_buf).cast_signed()).cast_unsigned();
        }
        FfiTypeDesc::U64 | FfiTypeDesc::S64 | FfiTypeDesc::Pointer => {
            frame.gpr_out[0] = read_ne_u64_slice(local_ret_buf);
        }
        FfiTypeDesc::F32 => {
            if let Some(src) = local_ret_buf.get(..4) {
                frame.vec_out[0][..4].copy_from_slice(src);
            }
        }
        FfiTypeDesc::F64 => {
            if let Some(src) = local_ret_buf.get(..8) {
                frame.vec_out[0][..8].copy_from_slice(src);
            }
        }
        FfiTypeDesc::Struct { size, .. } => {
            write_fallback_upcall_struct_return(rtype, *size, local_ret_buf, frame);
        }
    }
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn build_fallback_closure_callback<T: Thread + 'static>(
    vm: &Arc<T::Vm>,
    cif: PreparedCif,
    target_val: Value,
) -> Arc<UpcallCallback> {
    let vm_key = Arc::as_ptr(vm).cast::<()>().addr();
    let vm_weak = Arc::downgrade(vm);
    let stored_handle = tokio::runtime::Handle::try_current().ok();

    Arc::new(move |frame: &mut UpcallFrame| {
        let Some(vm) = vm_weak.upgrade() else {
            return;
        };
        #[cfg(target_arch = "aarch64")]
        let (mut arg_storage, indirect_ret_ptr) =
            marshal_upcall_args_aarch64(&cif, vm.native_memory(), frame);
        #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
        let (mut arg_storage, indirect_ret_ptr) = marshal_upcall_args_sysv(&cif, frame);
        #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
        let (mut arg_storage, indirect_ret_ptr) =
            marshal_upcall_args_win64(&cif, vm.native_memory(), frame);
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        let (mut arg_storage, indirect_ret_ptr): (Vec<Vec<u8>>, i64) = (Vec::new(), 0);

        let mut arg_ptrs: Vec<usize> = arg_storage
            .iter_mut()
            .map(|b| {
                if b.is_empty() {
                    0
                } else {
                    b.as_mut_ptr().expose_provenance()
                }
            })
            .collect();
        let mut local_ret_buf = vec![0u8; cif.rtype.byte_size().max(16)];
        let ret_ptr_addr = if indirect_ret_ptr != 0 {
            indirect_ret_ptr
        } else {
            i64::try_from(local_ret_buf.as_mut_ptr().expose_provenance()).unwrap_or(0)
        };
        let arg_ptrs_addr = if arg_ptrs.is_empty() {
            0i64
        } else {
            i64::try_from(arg_ptrs.as_mut_ptr().expose_provenance()).unwrap_or(0)
        };

        let invoke_res = block_on_upcall(stored_handle.as_ref(), async {
            invoke_upcall_static::<T>(
                &vm,
                vm_key,
                "jdk/internal/foreign/abi/fallback/LibFallback",
                "doUpcall(JJLjava/lang/invoke/MethodHandle;)V",
                &[
                    Value::Long(ret_ptr_addr),
                    Value::Long(arg_ptrs_addr),
                    target_val.clone(),
                ],
            )
            .await
        });
        drop(arg_ptrs);
        drop(arg_storage);

        if let Err(error) = invoke_res {
            tracing::error!("LibFallback closure upcall failed: {error}");
            return;
        }
        if indirect_ret_ptr == 0 {
            write_fallback_upcall_return(&cif.rtype, &local_ret_buf, frame);
        }
    })
}

#[cfg(not(target_family = "wasm"))]
#[expect(unsafe_code, reason = "reads caller stack arguments during C upcall")]
fn read_caller_stack(caller_sp: *const u8, offset: usize, len: usize) -> Vec<u8> {
    if caller_sp.is_null() || len == 0 {
        return vec![0u8; len];
    }
    let mut out = vec![0u8; len];
    // SAFETY: `caller_sp` points to the native caller's outgoing stack frame during the upcall.
    unsafe {
        std::ptr::copy_nonoverlapping(caller_sp.add(offset), out.as_mut_ptr(), len);
    }
    out
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn test_fallback_upcall_return_and_stack_read() {
        assert_eq!(read_caller_stack(std::ptr::null(), 0, 4), vec![0; 4]);
        let src = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        assert_eq!(read_caller_stack(src.as_ptr(), 0, 0), [] as [u8; 0]);
        assert_eq!(read_caller_stack(src.as_ptr(), 0, 4), vec![1, 2, 3, 4]);

        let mut frame = UpcallFrame::default();
        let mixed = FfiTypeDesc::Struct {
            size: 16,
            alignment: 8,
            fields: vec![(0, FfiTypeDesc::S64), (8, FfiTypeDesc::F64)],
        };
        for ty in [
            FfiTypeDesc::Void,
            FfiTypeDesc::U8,
            FfiTypeDesc::S8,
            FfiTypeDesc::U16,
            FfiTypeDesc::S16,
            FfiTypeDesc::U32,
            FfiTypeDesc::S32,
            FfiTypeDesc::U64,
            FfiTypeDesc::S64,
            FfiTypeDesc::Pointer,
            FfiTypeDesc::F32,
            FfiTypeDesc::F64,
        ] {
            write_fallback_upcall_return(&ty, &src, &mut frame);
        }
        assert_eq!(frame.vec_out[0].get(..8), src.get(..8));

        let mut frame = UpcallFrame::default();
        write_fallback_upcall_return(&mixed, &src, &mut frame);
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        assert_eq!(frame.gpr_out[0].to_ne_bytes(), src[..8]);
        #[cfg(all(target_arch = "x86_64", not(windows)))]
        assert_eq!(frame.vec_out[0].get(..8), src.get(8..16));
        #[cfg(target_arch = "aarch64")]
        assert_eq!(frame.gpr_out[1].to_ne_bytes(), src[8..]);
    }

    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    #[test]
    fn test_marshal_upcall_args_sysv_spills_and_structs() {
        let mixed16 = FfiTypeDesc::Struct {
            size: 16,
            alignment: 8,
            fields: vec![(0, FfiTypeDesc::S64), (8, FfiTypeDesc::F64)],
        };
        let big24 = FfiTypeDesc::Struct {
            size: 24,
            alignment: 8,
            fields: vec![
                (0, FfiTypeDesc::S64),
                (8, FfiTypeDesc::S64),
                (16, FfiTypeDesc::S64),
            ],
        };
        let mut arg_types = vec![FfiTypeDesc::Void, mixed16.clone(), big24.clone()];
        arg_types.extend(std::iter::repeat_n(FfiTypeDesc::F32, 9));
        arg_types.extend(std::iter::repeat_n(FfiTypeDesc::F64, 2));
        arg_types.extend(std::iter::repeat_n(FfiTypeDesc::S64, 7));
        arg_types.push(mixed16);

        let cif = PreparedCif {
            rtype: big24,
            arg_types,
            nfixedargs: None,
        };
        let stack = [0x33u8; 256];
        let mut frame = UpcallFrame {
            caller_sp: stack.as_ptr(),
            ..Default::default()
        };
        frame.gpr_in[0] = 0x1000;
        let (args, ind_ret) = marshal_upcall_args_sysv(&cif, &frame);
        assert_eq!(ind_ret, 0x1000);
        assert_eq!(args.len(), cif.arg_types.len());
    }

    #[tokio::test]
    async fn test_build_fallback_closure_callback_direct() -> ristretto_types::Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let cif = PreparedCif {
            rtype: FfiTypeDesc::S32,
            arg_types: vec![FfiTypeDesc::Void, FfiTypeDesc::S32],
            nfixedargs: None,
        };
        let cb =
            build_fallback_closure_callback::<ristretto_vm::Thread>(&vm, cif, Value::Object(None));
        let mut frame = UpcallFrame::default();
        cb(&mut frame);
        Ok(())
    }
}
