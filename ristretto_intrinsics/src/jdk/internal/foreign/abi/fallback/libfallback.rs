//! `jdk.internal.foreign.abi.fallback.LibFallback` intrinsics backed directly by Ristretto's
//! native ABI downcall and upcall trampoline engine (no external `libffi` dependency required).

use crate::foreign_memory;
use crate::jdk::internal::foreign::abi::native_call::{
    DowncallFrame, free_upcall_stub, invoke_raw_downcall, resolve_heap_or_native_address,
};
#[cfg(not(target_family = "wasm"))]
use crate::jdk::internal::foreign::abi::native_call::{
    UpcallCallback, UpcallFrame, block_on_upcall, invoke_upcall_static, register_upcall_stub,
};
use crate::native_library::FFM_SUPPORTED;
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{NativeMemory, Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::Arc;

const FFI_OK: i32 = 0;
const FFI_BAD_TYPEDEF: i32 = 1;
const FFI_BAD_ABI: i32 = 2;
const FFI_DEFAULT_ABI: i32 = 1;
const SIZEOF_CIF: i64 = 64;

const FFI_TYPE_VOID_TAG: u16 = 0;
const FFI_TYPE_FLOAT_TAG: u16 = 2;
const FFI_TYPE_DOUBLE_TAG: u16 = 3;
const FFI_TYPE_UINT8_TAG: u16 = 5;
const FFI_TYPE_SINT8_TAG: u16 = 6;
const FFI_TYPE_UINT16_TAG: u16 = 7;
const FFI_TYPE_SINT16_TAG: u16 = 8;
const FFI_TYPE_UINT32_TAG: u16 = 9;
const FFI_TYPE_SINT32_TAG: u16 = 10;
const FFI_TYPE_UINT64_TAG: u16 = 11;
const FFI_TYPE_SINT64_TAG: u16 = 12;
const FFI_TYPE_STRUCT_TAG: u16 = 13;
const FFI_TYPE_POINTER_TAG: u16 = 14;

/// Binary layout matching `jdk.internal.foreign.abi.fallback.FFIType.LAYOUT` (`ffi_type` in C).
#[repr(C)]
struct RawFfiType {
    size: usize,
    alignment: u16,
    type_tag: u16,
    elements: *const *const Self,
}

// SAFETY: Static primitive `RawFfiType` descriptors are immutable and hold null `elements`.
#[expect(unsafe_code, reason = "immutable static FFI type descriptors")]
unsafe impl Sync for RawFfiType {}

const fn primitive_ffi_type(size: usize, alignment: u16, type_tag: u16) -> RawFfiType {
    RawFfiType {
        size,
        alignment,
        type_tag,
        elements: std::ptr::null(),
    }
}

static FFI_TYPE_VOID_DESC: RawFfiType = primitive_ffi_type(0, 1, FFI_TYPE_VOID_TAG);
static FFI_TYPE_UINT8_DESC: RawFfiType = primitive_ffi_type(1, 1, FFI_TYPE_UINT8_TAG);
static FFI_TYPE_SINT8_DESC: RawFfiType = primitive_ffi_type(1, 1, FFI_TYPE_SINT8_TAG);
static FFI_TYPE_UINT16_DESC: RawFfiType = primitive_ffi_type(2, 2, FFI_TYPE_UINT16_TAG);
static FFI_TYPE_SINT16_DESC: RawFfiType = primitive_ffi_type(2, 2, FFI_TYPE_SINT16_TAG);
static FFI_TYPE_UINT32_DESC: RawFfiType = primitive_ffi_type(4, 4, FFI_TYPE_UINT32_TAG);
static FFI_TYPE_SINT32_DESC: RawFfiType = primitive_ffi_type(4, 4, FFI_TYPE_SINT32_TAG);
static FFI_TYPE_UINT64_DESC: RawFfiType = primitive_ffi_type(8, 8, FFI_TYPE_UINT64_TAG);
static FFI_TYPE_SINT64_DESC: RawFfiType = primitive_ffi_type(8, 8, FFI_TYPE_SINT64_TAG);
static FFI_TYPE_FLOAT_DESC: RawFfiType = primitive_ffi_type(4, 4, FFI_TYPE_FLOAT_TAG);
static FFI_TYPE_DOUBLE_DESC: RawFfiType = primitive_ffi_type(8, 8, FFI_TYPE_DOUBLE_TAG);
static FFI_TYPE_POINTER_DESC: RawFfiType =
    primitive_ffi_type(size_of::<usize>(), 8, FFI_TYPE_POINTER_TAG);

#[expect(clippy::cast_possible_wrap, reason = "pointer address to Java long")]
fn static_ffi_type_addr(desc: &'static RawFfiType) -> i64 {
    std::ptr::from_ref(desc).expose_provenance() as i64
}

#[derive(Clone, Debug)]
enum FfiTypeDesc {
    Void,
    U8,
    S8,
    U16,
    S16,
    U32,
    S32,
    U64,
    S64,
    F32,
    F64,
    Pointer,
    Struct {
        size: usize,
        alignment: usize,
        fields: Vec<(usize, Self)>,
    },
}

impl FfiTypeDesc {
    fn byte_size(&self) -> usize {
        match self {
            Self::Void => 0,
            Self::U8 | Self::S8 => 1,
            Self::U16 | Self::S16 => 2,
            Self::U32 | Self::S32 | Self::F32 => 4,
            Self::U64 | Self::S64 | Self::F64 => 8,
            Self::Pointer => size_of::<usize>(),
            Self::Struct { size, .. } => *size,
        }
    }

    fn alignment(&self) -> usize {
        match self {
            Self::Void | Self::U8 | Self::S8 => 1,
            Self::U16 | Self::S16 => 2,
            Self::U32 | Self::S32 | Self::F32 => 4,
            Self::U64 | Self::S64 | Self::F64 => 8,
            Self::Pointer => align_of::<usize>(),
            Self::Struct { alignment, .. } => *alignment,
        }
    }

    /// Detects an `AArch64` Homogeneous Floating-point Aggregate (1..=4 identical float or double
    /// leaf fields). Returns `Some((is_double, count))`.
    #[cfg(target_arch = "aarch64")]
    fn hfa_info(&self) -> Option<(bool, usize)> {
        fn collect_leaves(ty: &FfiTypeDesc, out: &mut Vec<bool>) -> bool {
            match ty {
                FfiTypeDesc::F32 => {
                    out.push(false);
                    true
                }
                FfiTypeDesc::F64 => {
                    out.push(true);
                    true
                }
                FfiTypeDesc::Struct { fields, .. } => {
                    if fields.is_empty() {
                        return false;
                    }
                    for (_, field) in fields {
                        if !collect_leaves(field, out) {
                            return false;
                        }
                    }
                    true
                }
                _ => false,
            }
        }
        if !matches!(self, Self::Struct { .. }) {
            return None;
        }
        let mut leaves = Vec::new();
        if !collect_leaves(self, &mut leaves) || leaves.is_empty() || leaves.len() > 4 {
            return None;
        }
        let is_double = *leaves.first()?;
        leaves
            .iter()
            .all(|&b| b == is_double)
            .then_some((is_double, leaves.len()))
    }

    /// Classifies an `x86_64` `SysV` `<= 16`-byte struct into 1 or 2 eightbytes (`true` = SSE,
    /// `false` = INTEGER). Returns `None` if passed/returned in memory (`> 16` bytes).
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    fn sysv_eightbytes(&self) -> Option<Vec<bool>> {
        fn mark_fields(ty: &FfiTypeDesc, base_offset: usize, classes: &mut [Option<bool>]) {
            match ty {
                FfiTypeDesc::F32 | FfiTypeDesc::F64 => {
                    let eb = base_offset / 8;
                    if let Some(slot) = classes.get_mut(eb)
                        && slot.is_none()
                    {
                        *slot = Some(true);
                    }
                }
                FfiTypeDesc::Struct { fields, .. } => {
                    for (off, field) in fields {
                        mark_fields(field, base_offset + *off, classes);
                    }
                }
                FfiTypeDesc::Void => {}
                _ => {
                    let eb = base_offset / 8;
                    if let Some(slot) = classes.get_mut(eb) {
                        *slot = Some(false);
                    }
                }
            }
        }
        let Self::Struct { size, .. } = self else {
            return None;
        };
        if *size == 0 || *size > 16 {
            return None;
        }
        let count = (*size).div_ceil(8);
        let mut classes = vec![None; count];
        mark_fields(self, 0, &mut classes);
        Some(classes.into_iter().map(|c| c.unwrap_or(false)).collect())
    }
}

#[derive(Clone, Debug)]
struct PreparedCif {
    rtype: FfiTypeDesc,
    arg_types: Vec<FfiTypeDesc>,
    nfixedargs: Option<usize>,
}

#[derive(Debug, Default)]
struct FallbackCifRegistry {
    cifs: parking_lot::RwLock<HashMap<i64, PreparedCif>>,
}

fn cif_registry<V: VM + ?Sized>(vm: &V) -> Result<Arc<FallbackCifRegistry>> {
    vm.resource_manager()
        .get_or_init(FallbackCifRegistry::default)
}

fn read_usize_from_mem(native_mem: &NativeMemory, addr: i64) -> Option<usize> {
    if size_of::<usize>() == 8 {
        foreign_memory::read_i64(native_mem, addr)
            .map(|v| usize::try_from(v.cast_unsigned()).ok())?
    } else {
        foreign_memory::read_i32(native_mem, addr)
            .map(|v| usize::try_from(v.cast_unsigned()).ok())?
    }
}

fn write_usize_to_mem(native_mem: &NativeMemory, addr: i64, value: usize) {
    if size_of::<usize>() == 8 {
        foreign_memory::write_i64(native_mem, addr, (value as u64).cast_signed());
    } else {
        #[expect(clippy::cast_possible_truncation)]
        foreign_memory::write_i32(native_mem, addr, (value as u32).cast_signed());
    }
}

fn decode_static_ffi_type(type_ptr: i64) -> Option<FfiTypeDesc> {
    let entries: [(&'static RawFfiType, FfiTypeDesc); 12] = [
        (&FFI_TYPE_VOID_DESC, FfiTypeDesc::Void),
        (&FFI_TYPE_UINT8_DESC, FfiTypeDesc::U8),
        (&FFI_TYPE_SINT8_DESC, FfiTypeDesc::S8),
        (&FFI_TYPE_UINT16_DESC, FfiTypeDesc::U16),
        (&FFI_TYPE_SINT16_DESC, FfiTypeDesc::S16),
        (&FFI_TYPE_UINT32_DESC, FfiTypeDesc::U32),
        (&FFI_TYPE_SINT32_DESC, FfiTypeDesc::S32),
        (&FFI_TYPE_UINT64_DESC, FfiTypeDesc::U64),
        (&FFI_TYPE_SINT64_DESC, FfiTypeDesc::S64),
        (&FFI_TYPE_FLOAT_DESC, FfiTypeDesc::F32),
        (&FFI_TYPE_DOUBLE_DESC, FfiTypeDesc::F64),
        (&FFI_TYPE_POINTER_DESC, FfiTypeDesc::Pointer),
    ];
    for (desc, kind) in entries {
        if type_ptr == static_ffi_type_addr(desc) {
            return Some(kind);
        }
    }
    None
}

fn compute_and_decode_ffi_type(
    native_mem: &NativeMemory,
    type_ptr: i64,
    offsets_ptr: i64,
) -> Option<FfiTypeDesc> {
    if type_ptr == 0 {
        return None;
    }
    if let Some(primitive) = decode_static_ffi_type(type_ptr) {
        return Some(primitive);
    }
    let size_off = 0i64;
    let align_off = i64::try_from(size_of::<usize>()).ok()?;
    let tag_off = align_off + 2;
    let elems_off = i64::try_from(std::mem::offset_of!(RawFfiType, elements)).ok()?;

    let tag = foreign_memory::read_i16(native_mem, type_ptr + tag_off)?.cast_unsigned();
    match tag {
        FFI_TYPE_VOID_TAG => Some(FfiTypeDesc::Void),
        FFI_TYPE_UINT8_TAG => Some(FfiTypeDesc::U8),
        FFI_TYPE_SINT8_TAG => Some(FfiTypeDesc::S8),
        FFI_TYPE_UINT16_TAG => Some(FfiTypeDesc::U16),
        FFI_TYPE_SINT16_TAG => Some(FfiTypeDesc::S16),
        FFI_TYPE_UINT32_TAG => Some(FfiTypeDesc::U32),
        FFI_TYPE_SINT32_TAG => Some(FfiTypeDesc::S32),
        FFI_TYPE_UINT64_TAG => Some(FfiTypeDesc::U64),
        FFI_TYPE_SINT64_TAG => Some(FfiTypeDesc::S64),
        FFI_TYPE_FLOAT_TAG => Some(FfiTypeDesc::F32),
        FFI_TYPE_DOUBLE_TAG => Some(FfiTypeDesc::F64),
        FFI_TYPE_POINTER_TAG => Some(FfiTypeDesc::Pointer),
        FFI_TYPE_STRUCT_TAG => {
            let elements_ptr =
                i64::try_from(read_usize_from_mem(native_mem, type_ptr + elems_off)?).ok()?;
            if elements_ptr == 0 {
                return None;
            }
            let ptr_size = i64::try_from(size_of::<usize>()).ok()?;
            let mut fields = Vec::new();
            let mut offset = 0usize;
            let mut max_align = 1usize;
            let mut idx = 0i64;
            loop {
                let elem_ptr = i64::try_from(read_usize_from_mem(
                    native_mem,
                    elements_ptr + idx * ptr_size,
                )?)
                .ok()?;
                if elem_ptr == 0 {
                    break;
                }
                let elem_desc = compute_and_decode_ffi_type(native_mem, elem_ptr, 0)?;
                let elem_align = elem_desc.alignment().max(1);
                max_align = max_align.max(elem_align);
                offset = offset.div_ceil(elem_align) * elem_align;
                if offsets_ptr != 0 {
                    write_usize_to_mem(native_mem, offsets_ptr + idx * ptr_size, offset);
                }
                let elem_size = elem_desc.byte_size();
                fields.push((offset, elem_desc));
                offset = offset.checked_add(elem_size)?;
                idx += 1;
            }
            let total_size = offset.div_ceil(max_align) * max_align;
            write_usize_to_mem(native_mem, type_ptr + size_off, total_size);
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i16(
                native_mem,
                type_ptr + align_off,
                (max_align as u16).cast_signed(),
            );
            Some(FfiTypeDesc::Struct {
                size: total_size,
                alignment: max_align,
                fields,
            })
        }
        _ => None,
    }
}

fn read_scalar_u64(native_mem: &NativeMemory, ty: &FfiTypeDesc, ptr: i64) -> Result<u64> {
    match ty {
        FfiTypeDesc::U8 => Ok(u64::from(
            foreign_memory::read_i8(native_mem, ptr)
                .unwrap_or(0)
                .cast_unsigned(),
        )),
        FfiTypeDesc::S8 => {
            Ok(i64::from(foreign_memory::read_i8(native_mem, ptr).unwrap_or(0)).cast_unsigned())
        }
        FfiTypeDesc::U16 => Ok(u64::from(
            foreign_memory::read_i16(native_mem, ptr)
                .unwrap_or(0)
                .cast_unsigned(),
        )),
        FfiTypeDesc::S16 => {
            Ok(i64::from(foreign_memory::read_i16(native_mem, ptr).unwrap_or(0)).cast_unsigned())
        }
        FfiTypeDesc::U32 => Ok(u64::from(
            foreign_memory::read_i32(native_mem, ptr)
                .unwrap_or(0)
                .cast_unsigned(),
        )),
        FfiTypeDesc::S32 => {
            Ok(i64::from(foreign_memory::read_i32(native_mem, ptr).unwrap_or(0)).cast_unsigned())
        }
        FfiTypeDesc::U64 | FfiTypeDesc::S64 | FfiTypeDesc::Pointer => {
            Ok(foreign_memory::read_i64(native_mem, ptr)
                .unwrap_or(0)
                .cast_unsigned())
        }
        FfiTypeDesc::F32 => Ok(u64::from(
            foreign_memory::read_f32(native_mem, ptr)
                .unwrap_or(0.0)
                .to_bits(),
        )),
        FfiTypeDesc::F64 => Ok(foreign_memory::read_f64(native_mem, ptr)
            .unwrap_or(0.0)
            .to_bits()),
        FfiTypeDesc::Void | FfiTypeDesc::Struct { .. } => {
            Err(InternalError("expected scalar FFI type".to_string()))
        }
    }
}

struct FallbackDowncallArgs<'a> {
    cif_addr: i64,
    fn_addr: i64,
    rvalue_addr: i64,
    avalues_addr: i64,
    captured_state_addr: i64,
    captured_state_mask: i32,
    heap_bases: Option<&'a [Value]>,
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
        let offset = foreign_memory::read_i64(native_mem, val_ptr).unwrap_or(0);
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
        )
        .unwrap_or(0);
        let is_macos_vararg =
            cfg!(target_os = "macos") && cif.nfixedargs.is_some_and(|fixed| arg_idx >= fixed);

        match arg_ty {
            FfiTypeDesc::Void => {}
            FfiTypeDesc::F32 if !windows_variadic => {
                let bits = foreign_memory::read_f32(native_mem, val_ptr)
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
                let bits = foreign_memory::read_f64(native_mem, val_ptr)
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
                let bytes = foreign_memory::read_bytes(native_mem, val_ptr, *size);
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
        )
        .unwrap_or(0);
        match arg_ty {
            FfiTypeDesc::Void => {}
            FfiTypeDesc::F32 => {
                let bits = foreign_memory::read_f32(native_mem, val_ptr)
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
                let bits = foreign_memory::read_f64(native_mem, val_ptr)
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
                let bytes = foreign_memory::read_bytes(native_mem, val_ptr, *size);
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
        )
        .unwrap_or(0);
        match arg_ty {
            FfiTypeDesc::Void => {}
            FfiTypeDesc::F32 => {
                let bits = foreign_memory::read_f32(native_mem, val_ptr)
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
                let bits = foreign_memory::read_f64(native_mem, val_ptr)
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
                let bytes = foreign_memory::read_bytes(native_mem, val_ptr, *size);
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

#[cfg_attr(
    not(target_arch = "aarch64"),
    expect(
        clippy::unnecessary_wraps,
        reason = "aarch64 HFA return marshaling performs fallible offset conversion"
    )
)]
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
            );
        }
        FfiTypeDesc::U16 | FfiTypeDesc::S16 => {
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i16(
                native_mem,
                rvalue_addr,
                (frame.gpr_out[0] as u16).cast_signed(),
            );
        }
        FfiTypeDesc::U32 | FfiTypeDesc::S32 => {
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i32(
                native_mem,
                rvalue_addr,
                (frame.gpr_out[0] as u32).cast_signed(),
            );
        }
        FfiTypeDesc::U64 | FfiTypeDesc::S64 | FfiTypeDesc::Pointer => {
            foreign_memory::write_i64(native_mem, rvalue_addr, frame.gpr_out[0].cast_signed());
        }
        FfiTypeDesc::F32 => {
            foreign_memory::write_bytes(native_mem, rvalue_addr, &frame.vec_out[0][..4]);
        }
        FfiTypeDesc::F64 => {
            foreign_memory::write_bytes(native_mem, rvalue_addr, &frame.vec_out[0][..8]);
        }
        FfiTypeDesc::Struct { size, .. } => {
            #[cfg(target_arch = "aarch64")]
            {
                if let Some((is_double, count)) = rtype.hfa_info() {
                    let elem_size = if is_double { 8 } else { 4 };
                    for (k, vec_slot) in frame.vec_out.iter().take(count).enumerate() {
                        let off = i64::try_from(k * elem_size)?;
                        if let Some(bytes) = vec_slot.get(..elem_size) {
                            foreign_memory::write_bytes(native_mem, rvalue_addr + off, bytes);
                        }
                    }
                } else {
                    let mut raw = [0u8; 16];
                    raw[..8].copy_from_slice(&frame.gpr_out[0].to_ne_bytes());
                    raw[8..16].copy_from_slice(&frame.gpr_out[1].to_ne_bytes());
                    if let Some(slice) = raw.get(..(*size).min(16)) {
                        foreign_memory::write_bytes(native_mem, rvalue_addr, slice);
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
                        foreign_memory::write_bytes(native_mem, rvalue_addr, slice);
                    }
                }
            }
            #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
            {
                let raw = frame.gpr_out[0].to_ne_bytes();
                if let Some(slice) = raw.get(..(*size).min(8)) {
                    foreign_memory::write_bytes(native_mem, rvalue_addr, slice);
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
fn execute_fallback_downcall<T: Thread + 'static>(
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
                    foreign_memory::read_bytes(native_mem, ptr_addr, *size)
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
fn build_fallback_closure_callback<T: Thread + 'static>(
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

#[cfg(test)]
mod tests {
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
}
