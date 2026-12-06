use crate::foreign_memory;
use ristretto_types::{NativeMemory, Result, VM};
use std::collections::HashMap;
use std::sync::Arc;

pub(super) const FFI_OK: i32 = 0;
pub(super) const FFI_BAD_TYPEDEF: i32 = 1;
pub(super) const FFI_BAD_ABI: i32 = 2;
pub(super) const FFI_DEFAULT_ABI: i32 = 1;
pub(super) const SIZEOF_CIF: i64 = 64;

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
pub(super) const FFI_TYPE_STRUCT_TAG: u16 = 13;
const FFI_TYPE_POINTER_TAG: u16 = 14;

/// Binary layout matching `jdk.internal.foreign.abi.fallback.FFIType.LAYOUT` (`ffi_type` in C).
#[repr(C)]
pub(super) struct RawFfiType {
    size: usize,
    alignment: u16,
    type_tag: u16,
    pub(super) elements: *const *const Self,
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

pub(super) static FFI_TYPE_VOID_DESC: RawFfiType = primitive_ffi_type(0, 1, FFI_TYPE_VOID_TAG);
pub(super) static FFI_TYPE_UINT8_DESC: RawFfiType = primitive_ffi_type(1, 1, FFI_TYPE_UINT8_TAG);
pub(super) static FFI_TYPE_SINT8_DESC: RawFfiType = primitive_ffi_type(1, 1, FFI_TYPE_SINT8_TAG);
pub(super) static FFI_TYPE_UINT16_DESC: RawFfiType = primitive_ffi_type(2, 2, FFI_TYPE_UINT16_TAG);
pub(super) static FFI_TYPE_SINT16_DESC: RawFfiType = primitive_ffi_type(2, 2, FFI_TYPE_SINT16_TAG);
pub(super) static FFI_TYPE_UINT32_DESC: RawFfiType = primitive_ffi_type(4, 4, FFI_TYPE_UINT32_TAG);
pub(super) static FFI_TYPE_SINT32_DESC: RawFfiType = primitive_ffi_type(4, 4, FFI_TYPE_SINT32_TAG);
pub(super) static FFI_TYPE_UINT64_DESC: RawFfiType = primitive_ffi_type(8, 8, FFI_TYPE_UINT64_TAG);
pub(super) static FFI_TYPE_SINT64_DESC: RawFfiType = primitive_ffi_type(8, 8, FFI_TYPE_SINT64_TAG);
pub(super) static FFI_TYPE_FLOAT_DESC: RawFfiType = primitive_ffi_type(4, 4, FFI_TYPE_FLOAT_TAG);
pub(super) static FFI_TYPE_DOUBLE_DESC: RawFfiType = primitive_ffi_type(8, 8, FFI_TYPE_DOUBLE_TAG);
pub(super) static FFI_TYPE_POINTER_DESC: RawFfiType =
    primitive_ffi_type(size_of::<usize>(), 8, FFI_TYPE_POINTER_TAG);

#[expect(clippy::cast_possible_wrap, reason = "pointer address to Java long")]
pub(super) fn static_ffi_type_addr(desc: &'static RawFfiType) -> i64 {
    std::ptr::from_ref(desc).expose_provenance() as i64
}

#[derive(Clone, Debug)]
pub(super) enum FfiTypeDesc {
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
    pub(super) fn byte_size(&self) -> usize {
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

    pub(super) fn alignment(&self) -> usize {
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
    pub(super) fn hfa_info(&self) -> Option<(bool, usize)> {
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
    pub(super) fn sysv_eightbytes(&self) -> Option<Vec<bool>> {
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
pub(super) struct PreparedCif {
    pub(super) rtype: FfiTypeDesc,
    pub(super) arg_types: Vec<FfiTypeDesc>,
    pub(super) nfixedargs: Option<usize>,
}

#[derive(Debug, Default)]
pub(super) struct FallbackCifRegistry {
    pub(super) cifs: parking_lot::RwLock<HashMap<i64, PreparedCif>>,
}

pub(super) fn cif_registry<V: VM + ?Sized>(vm: &V) -> Result<Arc<FallbackCifRegistry>> {
    vm.resource_manager()
        .get_or_init(FallbackCifRegistry::default)
}

pub(super) fn read_usize_from_mem(native_mem: &NativeMemory, addr: i64) -> Option<usize> {
    if size_of::<usize>() == 8 {
        let v = foreign_memory::read_i64(native_mem, addr).ok()??;
        usize::try_from(v.cast_unsigned()).ok()
    } else {
        let v = foreign_memory::read_i32(native_mem, addr).ok()??;
        usize::try_from(v.cast_unsigned()).ok()
    }
}

pub(super) fn write_usize_to_mem(native_mem: &NativeMemory, addr: i64, value: usize) -> Option<()> {
    if size_of::<usize>() == 8 {
        foreign_memory::write_i64(native_mem, addr, (value as u64).cast_signed()).ok()
    } else {
        #[expect(clippy::cast_possible_truncation)]
        foreign_memory::write_i32(native_mem, addr, (value as u32).cast_signed()).ok()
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

pub(super) fn compute_and_decode_ffi_type(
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

    let tag = foreign_memory::read_i16(native_mem, type_ptr + tag_off)
        .ok()??
        .cast_unsigned();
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
                    write_usize_to_mem(native_mem, offsets_ptr + idx * ptr_size, offset)?;
                }
                let elem_size = elem_desc.byte_size();
                fields.push((offset, elem_desc));
                offset = offset.checked_add(elem_size)?;
                idx += 1;
            }
            let total_size = offset.div_ceil(max_align) * max_align;
            write_usize_to_mem(native_mem, type_ptr + size_off, total_size)?;
            #[expect(clippy::cast_possible_truncation)]
            foreign_memory::write_i16(
                native_mem,
                type_ptr + align_off,
                (max_align as u16).cast_signed(),
            )
            .ok()?;
            Some(FfiTypeDesc::Struct {
                size: total_size,
                alignment: max_align,
                fields,
            })
        }
        _ => None,
    }
}
