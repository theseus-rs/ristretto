#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
use super::ffi_types::PreparedCif;
use super::ffi_types::{FfiTypeDesc, cif_registry};
use crate::foreign_memory;
use crate::jdk::internal::foreign::abi::native_call::{
    DowncallFrame, invoke_raw_downcall, resolve_heap_or_native_address,
};
use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::{NativeMemory, Result, Thread, VM};
use std::sync::Arc;

fn read_scalar_u64(native_mem: &NativeMemory, ty: &FfiTypeDesc, ptr: i64) -> Result<u64> {
    match ty {
        FfiTypeDesc::U8 => Ok(u64::from(
            foreign_memory::read_i8(native_mem, ptr)?
                .unwrap_or(0)
                .cast_unsigned(),
        )),
        FfiTypeDesc::S8 => {
            Ok(i64::from(foreign_memory::read_i8(native_mem, ptr)?.unwrap_or(0)).cast_unsigned())
        }
        FfiTypeDesc::U16 => Ok(u64::from(
            foreign_memory::read_i16(native_mem, ptr)?
                .unwrap_or(0)
                .cast_unsigned(),
        )),
        FfiTypeDesc::S16 => {
            Ok(i64::from(foreign_memory::read_i16(native_mem, ptr)?.unwrap_or(0)).cast_unsigned())
        }
        FfiTypeDesc::U32 => Ok(u64::from(
            foreign_memory::read_i32(native_mem, ptr)?
                .unwrap_or(0)
                .cast_unsigned(),
        )),
        FfiTypeDesc::S32 => {
            Ok(i64::from(foreign_memory::read_i32(native_mem, ptr)?.unwrap_or(0)).cast_unsigned())
        }
        FfiTypeDesc::U64 | FfiTypeDesc::S64 | FfiTypeDesc::Pointer => {
            Ok(foreign_memory::read_i64(native_mem, ptr)?
                .unwrap_or(0)
                .cast_unsigned())
        }
        FfiTypeDesc::F32 => Ok(u64::from(
            foreign_memory::read_f32(native_mem, ptr)?
                .unwrap_or(0.0)
                .to_bits(),
        )),
        FfiTypeDesc::F64 => Ok(foreign_memory::read_f64(native_mem, ptr)?
            .unwrap_or(0.0)
            .to_bits()),
        FfiTypeDesc::Void | FfiTypeDesc::Struct { .. } => {
            Err(InternalError("expected scalar FFI type".to_string()))
        }
    }
}

pub(super) struct FallbackDowncallArgs<'a> {
    pub(super) cif_addr: i64,
    pub(super) fn_addr: i64,
    pub(super) rvalue_addr: i64,
    pub(super) avalues_addr: i64,
    pub(super) captured_state_addr: i64,
    pub(super) captured_state_mask: i32,
    pub(super) heap_bases: Option<&'a [Value]>,
}

fn resolve_arg_ptr_override(
    native_mem: &NativeMemory,
    heap_bases: Option<&[Value]>,
    arg_idx: usize,
    val_ptr: i64,
) -> Result<Option<u64>> {
    if let Some(bases) = heap_bases
        && let Some(base) = bases.get(arg_idx)
        && !base.is_null()
    {
        let offset = foreign_memory::read_i64(native_mem, val_ptr)?.unwrap_or(0);
        let addr = resolve_heap_or_native_address(base, offset)?;
        return Ok(Some(addr.cast_unsigned()));
    }
    Ok(None)
}

#[cfg(target_arch = "aarch64")]
fn push_aligned_stack(stack: &mut Vec<u8>, off: &mut usize, align: usize, data: &[u8]) {
    let aligned = (*off).div_ceil(align) * align;
    let end = aligned + data.len();
    if stack.len() < end {
        stack.resize(end, 0);
    }
    if let Some(dst) = stack.get_mut(aligned..end) {
        dst.copy_from_slice(data);
    }
    *off = end;
}

#[cfg(target_arch = "aarch64")]
#[expect(clippy::too_many_lines)]
fn marshal_downcall_aarch64(
    cif: &PreparedCif,
    native_mem: &NativeMemory,
    args: &FallbackDowncallArgs<'_>,
    frame: &mut DowncallFrame,
    stack_bytes: &mut Vec<u8>,
    temp_struct_copies: &mut Vec<Vec<u8>>,
    indirect_ret_buf: &mut Vec<u8>,
) -> Result<bool> {
    let ptr_size = i64::try_from(size_of::<usize>())?;
    // Windows lays out all arguments to a variadic function in consecutive stack slots.
    // After layout, the first eight slots are passed in x0 through x7.
    let windows_variadic = cfg!(target_os = "windows") && cif.nfixedargs.is_some();
    let mut next_gpr = if windows_variadic { 8 } else { 0 };
    let mut next_vec = 0usize;
    let mut stack_off = 0usize;
    // Large non-HFA struct return uses indirect pointer in x8.
    let used_indirect_ret = if let FfiTypeDesc::Struct { size, .. } = &cif.rtype
        && cif.rtype.hfa_info().is_none()
        && *size > 16
    {
        let ret_ptr = if args.rvalue_addr != 0 {
            args.rvalue_addr.cast_unsigned()
        } else {
            indirect_ret_buf.resize(*size, 0);
            indirect_ret_buf.as_mut_ptr().expose_provenance() as u64
        };
        frame.gpr_in[8] = ret_ptr;
        true
    } else {
        false
    };

    for (arg_idx, arg_ty) in cif.arg_types.iter().enumerate() {
        let val_ptr = foreign_memory::read_i64(
            native_mem,
            args.avalues_addr + i64::try_from(arg_idx)? * ptr_size,
        )?
        .unwrap_or(0);
        let is_macos_vararg =
            cfg!(target_os = "macos") && cif.nfixedargs.is_some_and(|fixed| arg_idx >= fixed);

        match arg_ty {
            FfiTypeDesc::Void => {}
            FfiTypeDesc::F32 if !windows_variadic => {
                let bits = foreign_memory::read_f32(native_mem, val_ptr)?
                    .unwrap_or(0.0)
                    .to_bits();
                if is_macos_vararg {
                    let promoted = f64::from(f32::from_bits(bits)).to_ne_bytes();
                    push_aligned_stack(stack_bytes, &mut stack_off, 8, &promoted);
                } else if let Some(vec_slot) = frame.vec_in.get_mut(next_vec) {
                    vec_slot[..4].copy_from_slice(&bits.to_ne_bytes());
                    next_vec += 1;
                } else {
                    let align = if cfg!(target_os = "macos") { 4 } else { 8 };
                    push_aligned_stack(stack_bytes, &mut stack_off, align, &bits.to_ne_bytes());
                }
            }
            FfiTypeDesc::F64 if !windows_variadic => {
                let bits = foreign_memory::read_f64(native_mem, val_ptr)?
                    .unwrap_or(0.0)
                    .to_bits();
                if !is_macos_vararg && let Some(vec_slot) = frame.vec_in.get_mut(next_vec) {
                    vec_slot[..8].copy_from_slice(&bits.to_ne_bytes());
                    next_vec += 1;
                } else {
                    push_aligned_stack(stack_bytes, &mut stack_off, 8, &bits.to_ne_bytes());
                }
            }
            FfiTypeDesc::Struct {
                size, alignment, ..
            } => {
                let bytes = foreign_memory::read_bytes(native_mem, val_ptr, *size)?;
                let stack_align = if is_macos_vararg {
                    8
                } else if cfg!(target_os = "macos") {
                    (*alignment).max(1)
                } else {
                    (*alignment).max(8)
                };
                if !windows_variadic && let Some((is_double, count)) = arg_ty.hfa_info() {
                    if !is_macos_vararg && next_vec + count <= 8 {
                        let elem_size = if is_double { 8 } else { 4 };
                        for k in 0..count {
                            let start = k * elem_size;
                            if let Some(vec_slot) = frame.vec_in.get_mut(next_vec)
                                && let Some(dst) = vec_slot.get_mut(..elem_size)
                                && let Some(src) = bytes.get(start..start + elem_size)
                            {
                                dst.copy_from_slice(src);
                            }
                            next_vec += 1;
                        }
                    } else {
                        if !is_macos_vararg {
                            next_vec = 8;
                        }
                        push_aligned_stack(stack_bytes, &mut stack_off, stack_align, &bytes);
                    }
                } else if *size <= 16 {
                    let nregs = (*size).div_ceil(8);
                    if !is_macos_vararg && next_gpr + nregs <= 8 {
                        for k in 0..nregs {
                            let mut word = [0u8; 8];
                            let start = k * 8;
                            let chunk = (*size - start).min(8);
                            if let (Some(dst), Some(src)) =
                                (word.get_mut(..chunk), bytes.get(start..start + chunk))
                            {
                                dst.copy_from_slice(src);
                            }
                            if let Some(gpr) = frame.gpr_in.get_mut(next_gpr) {
                                *gpr = u64::from_ne_bytes(word);
                            }
                            next_gpr += 1;
                        }
                    } else {
                        if !is_macos_vararg {
                            next_gpr = 8;
                        }
                        push_aligned_stack(stack_bytes, &mut stack_off, stack_align, &bytes);
                    }
                } else {
                    // > 16 bytes non-HFA struct: pass copy by reference.
                    temp_struct_copies.push(bytes);
                    let copy_ptr = temp_struct_copies
                        .last()
                        .map_or(0, |b| b.as_ptr().expose_provenance() as u64);
                    if !is_macos_vararg
                        && next_gpr < 8
                        && let Some(gpr) = frame.gpr_in.get_mut(next_gpr)
                    {
                        *gpr = copy_ptr;
                        next_gpr += 1;
                    } else {
                        push_aligned_stack(stack_bytes, &mut stack_off, 8, &copy_ptr.to_ne_bytes());
                    }
                }
            }
            scalar => {
                let word = if let Some(heap_ptr) =
                    resolve_arg_ptr_override(native_mem, args.heap_bases, arg_idx, val_ptr)?
                {
                    heap_ptr
                } else {
                    read_scalar_u64(native_mem, scalar, val_ptr)?
                };
                if !is_macos_vararg
                    && next_gpr < 8
                    && let Some(gpr) = frame.gpr_in.get_mut(next_gpr)
                {
                    *gpr = word;
                    next_gpr += 1;
                } else if is_macos_vararg || !cfg!(target_os = "macos") {
                    push_aligned_stack(stack_bytes, &mut stack_off, 8, &word.to_ne_bytes());
                } else {
                    let size = scalar.byte_size().clamp(1, 8);
                    let bytes = word.to_ne_bytes();
                    if let Some(src) = bytes.get(..size) {
                        push_aligned_stack(stack_bytes, &mut stack_off, size, src);
                    }
                }
            }
        }
    }
    if windows_variadic {
        stack_bytes.resize(stack_off.next_multiple_of(8), 0);
        for (reg, word) in frame.gpr_in[..8]
            .iter_mut()
            .zip(stack_bytes.as_chunks::<8>().0)
        {
            *reg = u64::from_ne_bytes(*word);
        }
        stack_bytes.drain(..stack_bytes.len().min(64));
    }
    Ok(used_indirect_ret)
}

#[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
#[expect(clippy::too_many_lines)]
fn marshal_downcall_sysv(
    cif: &PreparedCif,
    native_mem: &NativeMemory,
    args: &FallbackDowncallArgs<'_>,
    frame: &mut DowncallFrame,
    stack_bytes: &mut Vec<u8>,
    indirect_ret_buf: &mut Vec<u8>,
) -> Result<bool> {
    let ptr_size = i64::try_from(size_of::<usize>())?;
    let mut next_gpr = 0usize;
    let mut next_vec = 0usize;

    let used_indirect_ret = if let FfiTypeDesc::Struct { size, .. } = &cif.rtype
        && cif.rtype.sysv_eightbytes().is_none()
    {
        let ret_ptr = if args.rvalue_addr != 0 {
            args.rvalue_addr.cast_unsigned()
        } else {
            indirect_ret_buf.resize(*size, 0);
            indirect_ret_buf.as_mut_ptr().expose_provenance() as u64
        };
        frame.gpr_in[0] = ret_ptr; // rdi
        next_gpr = 1;
        true
    } else {
        false
    };

    let push_stack8 = |stack: &mut Vec<u8>, data: &[u8]| {
        let aligned = stack.len().div_ceil(8) * 8;
        stack.resize(aligned, 0);
        stack.extend_from_slice(data);
        let padded = stack.len().div_ceil(8) * 8;
        stack.resize(padded, 0);
    };

    for (arg_idx, arg_ty) in cif.arg_types.iter().enumerate() {
        let val_ptr = foreign_memory::read_i64(
            native_mem,
            args.avalues_addr + i64::try_from(arg_idx)? * ptr_size,
        )?
        .unwrap_or(0);
        match arg_ty {
            FfiTypeDesc::Void => {}
            FfiTypeDesc::F32 => {
                let bits = foreign_memory::read_f32(native_mem, val_ptr)?
                    .unwrap_or(0.0)
                    .to_bits();
                if let Some(vec_slot) = frame.vec_in.get_mut(next_vec) {
                    vec_slot[..4].copy_from_slice(&bits.to_ne_bytes());
                    next_vec += 1;
                } else {
                    push_stack8(stack_bytes, &u64::from(bits).to_ne_bytes());
                }
            }
            FfiTypeDesc::F64 => {
                let bits = foreign_memory::read_f64(native_mem, val_ptr)?
                    .unwrap_or(0.0)
                    .to_bits();
                if let Some(vec_slot) = frame.vec_in.get_mut(next_vec) {
                    vec_slot[..8].copy_from_slice(&bits.to_ne_bytes());
                    next_vec += 1;
                } else {
                    push_stack8(stack_bytes, &bits.to_ne_bytes());
                }
            }
            FfiTypeDesc::Struct { size, .. } => {
                let bytes = foreign_memory::read_bytes(native_mem, val_ptr, *size)?;
                if let Some(eightbytes) = arg_ty.sysv_eightbytes() {
                    let need_vec = eightbytes.iter().filter(|&&is_sse| is_sse).count();
                    let need_gpr = eightbytes.len() - need_vec;
                    if next_gpr + need_gpr <= 6 && next_vec + need_vec <= 8 {
                        for (eb_idx, &is_sse) in eightbytes.iter().enumerate() {
                            let start = eb_idx * 8;
                            let chunk = (*size - start).min(8);
                            let mut word = [0u8; 8];
                            if let (Some(dst), Some(src)) =
                                (word.get_mut(..chunk), bytes.get(start..start + chunk))
                            {
                                dst.copy_from_slice(src);
                            }
                            if is_sse {
                                if let Some(vec_slot) = frame.vec_in.get_mut(next_vec) {
                                    vec_slot[..8].copy_from_slice(&word);
                                }
                                next_vec += 1;
                            } else {
                                if let Some(gpr) = frame.gpr_in.get_mut(next_gpr) {
                                    *gpr = u64::from_ne_bytes(word);
                                }
                                next_gpr += 1;
                            }
                        }
                    } else {
                        push_stack8(stack_bytes, &bytes);
                    }
                } else {
                    push_stack8(stack_bytes, &bytes);
                }
            }
            scalar => {
                let word = if let Some(heap_ptr) =
                    resolve_arg_ptr_override(native_mem, args.heap_bases, arg_idx, val_ptr)?
                {
                    heap_ptr
                } else {
                    read_scalar_u64(native_mem, scalar, val_ptr)?
                };
                if next_gpr < 6
                    && let Some(gpr) = frame.gpr_in.get_mut(next_gpr)
                {
                    *gpr = word;
                    next_gpr += 1;
                } else {
                    push_stack8(stack_bytes, &word.to_ne_bytes());
                }
            }
        }
    }
    frame.extra = next_vec as u64;
    Ok(used_indirect_ret)
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[expect(clippy::too_many_lines)]
fn marshal_downcall_win64(
    cif: &PreparedCif,
    native_mem: &NativeMemory,
    args: &FallbackDowncallArgs<'_>,
    frame: &mut DowncallFrame,
    stack_bytes: &mut Vec<u8>,
    temp_struct_copies: &mut Vec<Vec<u8>>,
    indirect_ret_buf: &mut Vec<u8>,
) -> Result<bool> {
    let ptr_size = i64::try_from(size_of::<usize>())?;
    let mut slot = 0usize;
    stack_bytes.resize(32, 0); // Win64 32-byte shadow space

    let used_indirect_ret = if let FfiTypeDesc::Struct { size, .. } = &cif.rtype
        && !matches!(*size, 1 | 2 | 4 | 8)
    {
        let ret_ptr = if args.rvalue_addr != 0 {
            args.rvalue_addr.cast_unsigned()
        } else {
            indirect_ret_buf.resize(*size, 0);
            indirect_ret_buf.as_mut_ptr().expose_provenance() as u64
        };
        frame.gpr_in[0] = ret_ptr; // rcx
        slot = 1;
        true
    } else {
        false
    };

    for (arg_idx, arg_ty) in cif.arg_types.iter().enumerate() {
        let val_ptr = foreign_memory::read_i64(
            native_mem,
            args.avalues_addr + i64::try_from(arg_idx)? * ptr_size,
        )?
        .unwrap_or(0);
        match arg_ty {
            FfiTypeDesc::Void => {}
            FfiTypeDesc::F32 => {
                let bits = foreign_memory::read_f32(native_mem, val_ptr)?
                    .unwrap_or(0.0)
                    .to_bits();
                if slot < 4 {
                    if let Some(vec_slot) = frame.vec_in.get_mut(slot) {
                        vec_slot[..4].copy_from_slice(&bits.to_ne_bytes());
                    }
                    if let Some(gpr) = frame.gpr_in.get_mut(slot) {
                        *gpr = u64::from(bits);
                    }
                } else {
                    stack_bytes.extend_from_slice(&u64::from(bits).to_ne_bytes());
                }
                slot += 1;
            }
            FfiTypeDesc::F64 => {
                let bits = foreign_memory::read_f64(native_mem, val_ptr)?
                    .unwrap_or(0.0)
                    .to_bits();
                if slot < 4 {
                    if let Some(vec_slot) = frame.vec_in.get_mut(slot) {
                        vec_slot[..8].copy_from_slice(&bits.to_ne_bytes());
                    }
                    if let Some(gpr) = frame.gpr_in.get_mut(slot) {
                        *gpr = bits;
                    }
                } else {
                    stack_bytes.extend_from_slice(&bits.to_ne_bytes());
                }
                slot += 1;
            }
            FfiTypeDesc::Struct { size, .. } => {
                let bytes = foreign_memory::read_bytes(native_mem, val_ptr, *size)?;
                let word = if matches!(*size, 1 | 2 | 4 | 8) {
                    let mut w = [0u8; 8];
                    if let (Some(dst), Some(src)) = (w.get_mut(..*size), bytes.get(..*size)) {
                        dst.copy_from_slice(src);
                    }
                    u64::from_ne_bytes(w)
                } else {
                    temp_struct_copies.push(bytes);
                    temp_struct_copies
                        .last()
                        .map_or(0, |b| b.as_ptr().expose_provenance() as u64)
                };
                if slot < 4
                    && let Some(gpr) = frame.gpr_in.get_mut(slot)
                {
                    *gpr = word;
                } else {
                    stack_bytes.extend_from_slice(&word.to_ne_bytes());
                }
                slot += 1;
            }
            scalar => {
                let word = if let Some(heap_ptr) =
                    resolve_arg_ptr_override(native_mem, args.heap_bases, arg_idx, val_ptr)?
                {
                    heap_ptr
                } else {
                    read_scalar_u64(native_mem, scalar, val_ptr)?
                };
                if slot < 4
                    && let Some(gpr) = frame.gpr_in.get_mut(slot)
                {
                    *gpr = word;
                } else {
                    stack_bytes.extend_from_slice(&word.to_ne_bytes());
                }
                slot += 1;
            }
        }
    }
    Ok(used_indirect_ret)
}

fn write_fallback_downcall_return(
    native_mem: &NativeMemory,
    rtype: &FfiTypeDesc,
    rvalue_addr: i64,
    frame: &DowncallFrame,
) -> Result<()> {
    match rtype {
        FfiTypeDesc::Void => {}
        FfiTypeDesc::U8 | FfiTypeDesc::S8 => {
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i8(
                native_mem,
                rvalue_addr,
                (frame.gpr_out[0] as u8).cast_signed(),
            )?;
        }
        FfiTypeDesc::U16 | FfiTypeDesc::S16 => {
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i16(
                native_mem,
                rvalue_addr,
                (frame.gpr_out[0] as u16).cast_signed(),
            )?;
        }
        FfiTypeDesc::U32 | FfiTypeDesc::S32 => {
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i32(
                native_mem,
                rvalue_addr,
                (frame.gpr_out[0] as u32).cast_signed(),
            )?;
        }
        FfiTypeDesc::U64 | FfiTypeDesc::S64 | FfiTypeDesc::Pointer => {
            foreign_memory::write_i64(native_mem, rvalue_addr, frame.gpr_out[0].cast_signed())?;
        }
        FfiTypeDesc::F32 => {
            foreign_memory::write_bytes(native_mem, rvalue_addr, &frame.vec_out[0][..4])?;
        }
        FfiTypeDesc::F64 => {
            foreign_memory::write_bytes(native_mem, rvalue_addr, &frame.vec_out[0][..8])?;
        }
        FfiTypeDesc::Struct { size, .. } => {
            #[cfg(target_arch = "aarch64")]
            {
                if let Some((is_double, count)) = rtype.hfa_info() {
                    let elem_size = if is_double { 8 } else { 4 };
                    for (k, vec_slot) in frame.vec_out.iter().take(count).enumerate() {
                        let off = i64::try_from(k * elem_size)?;
                        if let Some(bytes) = vec_slot.get(..elem_size) {
                            foreign_memory::write_bytes(native_mem, rvalue_addr + off, bytes)?;
                        }
                    }
                } else {
                    let mut raw = [0u8; 16];
                    raw[..8].copy_from_slice(&frame.gpr_out[0].to_ne_bytes());
                    raw[8..16].copy_from_slice(&frame.gpr_out[1].to_ne_bytes());
                    if let Some(slice) = raw.get(..(*size).min(16)) {
                        foreign_memory::write_bytes(native_mem, rvalue_addr, slice)?;
                    }
                }
            }
            #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
            {
                if let Some(eightbytes) = rtype.sysv_eightbytes() {
                    let mut gpr_idx = 0usize;
                    let mut vec_idx = 0usize;
                    let mut raw = [0u8; 16];
                    for (eb_idx, &is_sse) in eightbytes.iter().enumerate() {
                        let start = eb_idx * 8;
                        if let Some(dst) = raw.get_mut(start..start + 8) {
                            if is_sse {
                                if let Some(vec_slot) = frame.vec_out.get(vec_idx) {
                                    dst.copy_from_slice(&vec_slot[..8]);
                                }
                                vec_idx += 1;
                            } else {
                                if let Some(&gpr) = frame.gpr_out.get(gpr_idx) {
                                    dst.copy_from_slice(&gpr.to_ne_bytes());
                                }
                                gpr_idx += 1;
                            }
                        }
                    }
                    if let Some(slice) = raw.get(..(*size).min(16)) {
                        foreign_memory::write_bytes(native_mem, rvalue_addr, slice)?;
                    }
                }
            }
            #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
            {
                let raw = frame.gpr_out[0].to_ne_bytes();
                if let Some(slice) = raw.get(..(*size).min(8)) {
                    foreign_memory::write_bytes(native_mem, rvalue_addr, slice)?;
                }
            }
            #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
            {
                let _ = size;
            }
        }
    }
    Ok(())
}

/// Executes a prepared fallback CIF downcall against our universal native downcall trampoline.
pub(super) fn execute_fallback_downcall<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &FallbackDowncallArgs<'_>,
) -> Result<()> {
    let vm = thread.vm()?;
    let cif = cif_registry(vm.as_ref())?
        .cifs
        .read()
        .get(&args.cif_addr)
        .cloned()
        .ok_or_else(|| {
            InternalError(format!(
                "unprepared fallback CIF address: {}",
                args.cif_addr
            ))
        })?;
    let native_mem = vm.native_memory();

    let mut frame = DowncallFrame {
        target: args.fn_addr.cast_unsigned(),
        ..DowncallFrame::default()
    };

    // Keep temporary struct copy buffers alive for the duration of the native call.
    #[cfg_attr(
        not(any(
            target_arch = "aarch64",
            all(target_arch = "x86_64", target_os = "windows")
        )),
        expect(unused_mut, reason = "populated on aarch64 and Windows x86_64 ABIs")
    )]
    let mut temp_struct_copies: Vec<Vec<u8>> = Vec::new();
    let mut stack_bytes: Vec<u8> = Vec::new();
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(unused_mut, reason = "populated on native ABI architectures")
    )]
    let mut indirect_ret_buf: Vec<u8> = Vec::new();

    #[cfg(target_arch = "aarch64")]
    let used_indirect_ret = marshal_downcall_aarch64(
        &cif,
        native_mem,
        args,
        &mut frame,
        &mut stack_bytes,
        &mut temp_struct_copies,
        &mut indirect_ret_buf,
    )?;

    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    let used_indirect_ret = marshal_downcall_sysv(
        &cif,
        native_mem,
        args,
        &mut frame,
        &mut stack_bytes,
        &mut indirect_ret_buf,
    )?;

    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    let used_indirect_ret = marshal_downcall_win64(
        &cif,
        native_mem,
        args,
        &mut frame,
        &mut stack_bytes,
        &mut temp_struct_copies,
        &mut indirect_ret_buf,
    )?;

    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let used_indirect_ret = false;

    let aligned_stack_len = stack_bytes.len().div_ceil(16) * 16;
    stack_bytes.resize(aligned_stack_len, 0);
    if aligned_stack_len > 0 {
        frame.stack_args_ptr = stack_bytes.as_ptr();
        frame.stack_args_len = aligned_stack_len;
    }

    let needs_transition = args.heap_bases.is_none();
    invoke_raw_downcall(
        thread,
        &mut frame,
        needs_transition,
        args.captured_state_mask,
        args.captured_state_addr,
    )?;
    drop(temp_struct_copies);
    drop(indirect_ret_buf);

    if args.rvalue_addr == 0 || used_indirect_ret {
        return Ok(());
    }

    write_fallback_downcall_return(native_mem, &cif.rtype, args.rvalue_addr, &frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_scalar_and_write_return_all_types() -> Result<()> {
        let mem = NativeMemory::new();
        let addr = mem.allocate(32).expect("mem");
        mem.write_i64(addr, 0x0102_0304_0506_0708);

        for ty in [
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
            let _ = read_scalar_u64(&mem, &ty, addr)?;
        }
        assert!(read_scalar_u64(&mem, &FfiTypeDesc::Void, addr).is_err());
        assert!(
            read_scalar_u64(
                &mem,
                &FfiTypeDesc::Struct {
                    size: 8,
                    alignment: 8,
                    fields: vec![],
                },
                addr,
            )
            .is_err()
        );

        let mut frame = DowncallFrame::default();
        frame.gpr_out[0] = 0x1122_3344_5566_7788;
        frame.vec_out[0] = [0x55; 16];
        let mixed_struct = FfiTypeDesc::Struct {
            size: 16,
            alignment: 8,
            fields: vec![(0, FfiTypeDesc::S64), (8, FfiTypeDesc::F64)],
        };
        for ty in [
            FfiTypeDesc::Void,
            FfiTypeDesc::U8,
            FfiTypeDesc::U16,
            FfiTypeDesc::U32,
            FfiTypeDesc::U64,
            FfiTypeDesc::F32,
            FfiTypeDesc::F64,
            mixed_struct,
        ] {
            write_fallback_downcall_return(&mem, &ty, addr, &frame)?;
        }
        mem.free(addr);
        Ok(())
    }

    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    #[test]
    fn test_marshal_downcall_sysv_spills_and_structs() -> Result<()> {
        let mem = NativeMemory::new();
        let val_buf = mem.allocate(64).expect("val");
        let avals = mem.allocate(32 * 8).expect("avals");
        for i in 0..32i64 {
            mem.write_i64(avals + i * 8, val_buf);
        }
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
        arg_types.push(mixed16); // spills because gpr+vec full

        let cif = PreparedCif {
            rtype: big24,
            arg_types,
            nfixedargs: None,
        };
        let args = FallbackDowncallArgs {
            cif_addr: 0,
            fn_addr: 0,
            rvalue_addr: 0,
            avalues_addr: avals,
            captured_state_addr: 0,
            captured_state_mask: 0,
            heap_bases: None,
        };
        let mut frame = DowncallFrame::default();
        let mut stack = Vec::new();
        let mut ind_ret = Vec::new();
        assert!(marshal_downcall_sysv(
            &cif,
            &mem,
            &args,
            &mut frame,
            &mut stack,
            &mut ind_ret
        )?);
        assert_ne!(stack, [] as [u8; 0]);
        assert_eq!(ind_ret.len(), 24);
        mem.free(val_buf);
        mem.free(avals);
        Ok(())
    }
}
