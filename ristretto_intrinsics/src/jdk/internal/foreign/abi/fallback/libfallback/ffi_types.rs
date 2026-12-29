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

/// Maximum nesting depth permitted when decoding recursive `FFI_TYPE_STRUCT` graphs.
const MAX_FFI_TYPE_DEPTH: usize = 64;
/// Maximum number of fields permitted in a single `FFI_TYPE_STRUCT` descriptor.
const MAX_FFI_STRUCT_FIELDS: usize = 4096;

pub(in crate::jdk::internal::foreign::abi) fn compute_and_decode_ffi_type(
    native_mem: &NativeMemory,
    type_ptr: i64,
    offsets_ptr: i64,
) -> Option<FfiTypeDesc> {
    compute_and_decode_ffi_type_inner(native_mem, type_ptr, offsets_ptr, 0)
}

fn compute_and_decode_ffi_type_inner(
    native_mem: &NativeMemory,
    type_ptr: i64,
    offsets_ptr: i64,
    depth: usize,
) -> Option<FfiTypeDesc> {
    if type_ptr == 0 || depth >= MAX_FFI_TYPE_DEPTH {
        return None;
    }
    if let Some(primitive) = decode_static_ffi_type(type_ptr) {
        return Some(primitive);
    }
    let size_off = 0i64;
    let align_off = i64::try_from(size_of::<usize>()).ok()?;
    let tag_off = align_off.checked_add(2)?;
    let elems_off = i64::try_from(std::mem::offset_of!(RawFfiType, elements)).ok()?;

    let tag_addr = type_ptr.checked_add(tag_off)?;
    let tag = foreign_memory::read_i16(native_mem, tag_addr)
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
            let elems_field_addr = type_ptr.checked_add(elems_off)?;
            let elements_ptr =
                i64::try_from(read_usize_from_mem(native_mem, elems_field_addr)?).ok()?;
            if elements_ptr == 0 {
                return None;
            }
            let ptr_size = i64::try_from(size_of::<usize>()).ok()?;
            let mut fields = Vec::new();
            let mut offset = 0usize;
            let mut max_align = 1usize;
            let mut idx = 0i64;
            loop {
                if fields.len() >= MAX_FFI_STRUCT_FIELDS {
                    return None;
                }
                let byte_idx = idx.checked_mul(ptr_size)?;
                let elem_slot_addr = elements_ptr.checked_add(byte_idx)?;
                let elem_ptr =
                    i64::try_from(read_usize_from_mem(native_mem, elem_slot_addr)?).ok()?;
                if elem_ptr == 0 {
                    break;
                }
                let elem_desc =
                    compute_and_decode_ffi_type_inner(native_mem, elem_ptr, 0, depth + 1)?;
                let elem_align = elem_desc.alignment().max(1);
                max_align = max_align.max(elem_align);
                offset = offset.checked_next_multiple_of(elem_align)?;
                if offsets_ptr != 0 {
                    let out_slot_addr = offsets_ptr.checked_add(byte_idx)?;
                    write_usize_to_mem(native_mem, out_slot_addr, offset)?;
                }
                let elem_size = elem_desc.byte_size();
                fields.push((offset, elem_desc));
                offset = offset.checked_add(elem_size)?;
                idx = idx.checked_add(1)?;
            }
            let total_size = offset.checked_next_multiple_of(max_align)?;
            let align_u16 = u16::try_from(max_align).ok()?;
            let size_addr = type_ptr.checked_add(size_off)?;
            let align_addr = type_ptr.checked_add(align_off)?;
            write_usize_to_mem(native_mem, size_addr, total_size)?;
            foreign_memory::write_i16(native_mem, align_addr, align_u16.cast_signed()).ok()?;
            Some(FfiTypeDesc::Struct {
                size: total_size,
                alignment: max_align,
                fields,
            })
        }
        _ => None,
    }
}

fn select_fuzz_ffi_tag(tag_sel: u8) -> u16 {
    match tag_sel % 16 {
        0 => FFI_TYPE_VOID_TAG,
        1 => FFI_TYPE_FLOAT_TAG,
        2 => FFI_TYPE_DOUBLE_TAG,
        3 => FFI_TYPE_UINT8_TAG,
        4 => FFI_TYPE_SINT8_TAG,
        5 => FFI_TYPE_UINT16_TAG,
        6 => FFI_TYPE_SINT16_TAG,
        7 => FFI_TYPE_UINT32_TAG,
        8 => FFI_TYPE_SINT32_TAG,
        9 => FFI_TYPE_UINT64_TAG,
        10 => FFI_TYPE_SINT64_TAG,
        11 => FFI_TYPE_POINTER_TAG,
        12..=14 => FFI_TYPE_STRUCT_TAG,
        _ => u16::from(tag_sel),
    }
}

fn check_decoded_ffi_type(desc: &FfiTypeDesc) -> bool {
    let size = desc.byte_size();
    let align = desc.alignment();
    if align == 0 {
        return false;
    }
    if matches!(desc, FfiTypeDesc::Struct { .. }) && !size.is_multiple_of(align) {
        return false;
    }
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    let _ = desc.sysv_eightbytes();
    #[cfg(target_arch = "aarch64")]
    let _ = desc.hfa_info();
    true
}

fn static_ffi_type_addrs() -> [i64; 12] {
    [
        static_ffi_type_addr(&FFI_TYPE_VOID_DESC),
        static_ffi_type_addr(&FFI_TYPE_UINT8_DESC),
        static_ffi_type_addr(&FFI_TYPE_SINT8_DESC),
        static_ffi_type_addr(&FFI_TYPE_UINT16_DESC),
        static_ffi_type_addr(&FFI_TYPE_SINT16_DESC),
        static_ffi_type_addr(&FFI_TYPE_UINT32_DESC),
        static_ffi_type_addr(&FFI_TYPE_SINT32_DESC),
        static_ffi_type_addr(&FFI_TYPE_UINT64_DESC),
        static_ffi_type_addr(&FFI_TYPE_SINT64_DESC),
        static_ffi_type_addr(&FFI_TYPE_FLOAT_DESC),
        static_ffi_type_addr(&FFI_TYPE_DOUBLE_DESC),
        static_ffi_type_addr(&FFI_TYPE_POINTER_DESC),
    ]
}

struct FuzzGraphLayout {
    static_addrs: [i64; 12],
    nodes_base: i64,
    node_count: usize,
    node_stride_i64: i64,
    slots_per_node: usize,
}

impl FuzzGraphLayout {
    fn select_elem_ptr(&self, sel: u8, slot: usize, next_byte: &mut impl FnMut() -> u8) -> usize {
        if slot + 1 == self.slots_per_node && (sel & 0x80) == 0 {
            return 0;
        }
        match sel % 16 {
            0 => 0,
            1..=12 => {
                let raw = self
                    .static_addrs
                    .get(usize::from((sel % 16) - 1))
                    .copied()
                    .unwrap_or(0);
                usize::try_from(raw).unwrap_or(0)
            }
            13 | 14 => {
                let target_idx = usize::from(next_byte()) % self.node_count;
                let target_addr =
                    self.nodes_base + i64::try_from(target_idx).unwrap_or(0) * self.node_stride_i64;
                usize::try_from(target_addr).unwrap_or(0)
            }
            _ => usize::from(next_byte()).wrapping_mul(0x0101_0101),
        }
    }
}

/// Fuzzing harness for the fallback binary `ffi_type` struct layout decoder.
///
/// Constructs an arbitrary graph of `RawFfiType` descriptors (including nested structs, cycles,
/// primitive tags, invalid tags, and out-of-bounds addresses) inside isolated managed
/// [`NativeMemory`] and verifies [`compute_and_decode_ffi_type`] never panics, overflows, or
/// violates layout invariants. Returns `true` if all invariants hold.
#[must_use]
pub(in crate::jdk::internal::foreign::abi) fn fuzz_ffi_type_decode(data: &[u8]) -> bool {
    let Some((&header, mut rest)) = data.split_first() else {
        return true;
    };
    let node_count = usize::from(header & 0x0F).max(1);
    let mem = NativeMemory::new();

    let ptr_size_usize = size_of::<usize>();
    let Ok(ptr_size) = i64::try_from(ptr_size_usize) else {
        return true;
    };
    let tag_off = ptr_size + 2;
    let Ok(elems_off) = i64::try_from(std::mem::offset_of!(RawFfiType, elements)) else {
        return true;
    };
    let node_stride = size_of::<RawFfiType>().max(32);
    let Ok(node_stride_i64) = i64::try_from(node_stride) else {
        return true;
    };

    let Some(nodes_base) = mem.allocate(node_count * node_stride) else {
        return true;
    };
    let slots_per_node = 8usize;
    let Some(elems_base) = mem.allocate(node_count * slots_per_node * ptr_size_usize) else {
        return true;
    };
    let Some(offsets_base) = mem.allocate(slots_per_node * ptr_size_usize) else {
        return true;
    };

    let layout = FuzzGraphLayout {
        static_addrs: static_ffi_type_addrs(),
        nodes_base,
        node_count,
        node_stride_i64,
        slots_per_node,
    };
    let mut next_byte = || -> u8 {
        if let Some((&b, tail)) = rest.split_first() {
            rest = tail;
            b
        } else {
            0
        }
    };

    for idx in 0..node_count {
        let Ok(idx_i64) = i64::try_from(idx) else {
            break;
        };
        let node_addr = nodes_base + idx_i64 * node_stride_i64;
        let tag = select_fuzz_ffi_tag(next_byte());
        mem.write_i16(node_addr + tag_off, tag.cast_signed());

        let node_elems_addr =
            elems_base + idx_i64 * i64::try_from(slots_per_node).unwrap_or(8) * ptr_size;
        let elems_field_val = match next_byte() % 8 {
            0 => 0usize,
            1 => usize::MAX,
            _ => usize::try_from(node_elems_addr).unwrap_or(0),
        };
        let _ = write_usize_to_mem(&mem, node_addr + elems_off, elems_field_val);

        for slot in 0..slots_per_node {
            let Ok(slot_i64) = i64::try_from(slot) else {
                break;
            };
            let sel = next_byte();
            let elem_ptr = layout.select_elem_ptr(sel, slot, &mut next_byte);
            let _ = write_usize_to_mem(&mem, node_elems_addr + slot_i64 * ptr_size, elem_ptr);
        }
    }

    if let Some(desc) = compute_and_decode_ffi_type(&mem, nodes_base, offsets_base)
        && !check_decoded_ffi_type(&desc)
    {
        return false;
    }
    if let Some(desc) = compute_and_decode_ffi_type(&mem, nodes_base, 0)
        && !check_decoded_ffi_type(&desc)
    {
        return false;
    }
    let raw_probe = i64::from(next_byte())
        .wrapping_shl(56)
        .wrapping_add(i64::from(next_byte()));
    if raw_probe != 0
        && let Some(desc) = compute_and_decode_ffi_type(&mem, raw_probe, 0)
        && !check_decoded_ffi_type(&desc)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_and_decode_rejects_cyclic_struct_without_stack_overflow() {
        let mem = NativeMemory::new();
        let ptr_size = i64::try_from(size_of::<usize>()).expect("ptr size");
        let tag_off = ptr_size + 2;
        let elems_off = i64::try_from(std::mem::offset_of!(RawFfiType, elements)).expect("offset");

        let struct_addr = mem.allocate(64).expect("struct");
        let elems_addr = mem.allocate(32).expect("elements");
        mem.write_i16(struct_addr + tag_off, FFI_TYPE_STRUCT_TAG.cast_signed());
        assert!(
            write_usize_to_mem(
                &mem,
                struct_addr + elems_off,
                usize::try_from(elems_addr).expect("addr"),
            )
            .is_some()
        );
        // Self-referential element pointing back to `struct_addr`.
        assert!(
            write_usize_to_mem(
                &mem,
                elems_addr,
                usize::try_from(struct_addr).expect("addr"),
            )
            .is_some()
        );
        assert!(write_usize_to_mem(&mem, elems_addr + ptr_size, 0).is_some());

        assert!(compute_and_decode_ffi_type(&mem, struct_addr, 0).is_none());
    }

    #[test]
    fn fuzz_ffi_type_decode_handles_malformed_and_cyclic_inputs() {
        assert!(fuzz_ffi_type_decode(&[]));
        assert!(fuzz_ffi_type_decode(&[0x03, 12, 2, 13, 0, 14, 0, 0, 0xFF]));
        assert!(fuzz_ffi_type_decode(&[0x0F; 128]));
        for seed in 0u8..32 {
            let data: Vec<u8> = (0..64u8)
                .map(|i| seed.wrapping_mul(17).wrapping_add(i))
                .collect();
            assert!(fuzz_ffi_type_decode(&data));
        }
    }

    #[test]
    fn test_ffi_type_helpers_and_edge_cases() {
        let _ = primitive_ffi_type(1, 1, FFI_TYPE_UINT8_TAG);
        assert!(!check_decoded_ffi_type(&FfiTypeDesc::Struct {
            size: 4,
            alignment: 0,
            fields: vec![],
        }));
        assert!(!check_decoded_ffi_type(&FfiTypeDesc::Struct {
            size: 5,
            alignment: 4,
            fields: vec![],
        }));

        #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
        {
            assert_eq!(FfiTypeDesc::S32.sysv_eightbytes(), None);
            assert_eq!(
                FfiTypeDesc::Struct {
                    size: 0,
                    alignment: 1,
                    fields: vec![],
                }
                .sysv_eightbytes(),
                None
            );
            assert_eq!(
                FfiTypeDesc::Struct {
                    size: 24,
                    alignment: 8,
                    fields: vec![],
                }
                .sysv_eightbytes(),
                None
            );
            let nested = FfiTypeDesc::Struct {
                size: 16,
                alignment: 8,
                fields: vec![
                    (0, FfiTypeDesc::Void),
                    (0, FfiTypeDesc::F64),
                    (
                        8,
                        FfiTypeDesc::Struct {
                            size: 4,
                            alignment: 4,
                            fields: vec![(0, FfiTypeDesc::S32)],
                        },
                    ),
                ],
            };
            assert_eq!(nested.sysv_eightbytes(), Some(vec![true, false]));
        }
    }

    #[test]
    fn test_compute_and_decode_non_static_tags_and_limits() {
        let mem = NativeMemory::new();
        let ptr_size = i64::try_from(size_of::<usize>()).expect("ptr size");
        let tag_off = ptr_size + 2;
        let elems_off = i64::try_from(std::mem::offset_of!(RawFfiType, elements)).expect("offset");
        let node = mem.allocate(64).expect("node");
        for tag in [
            FFI_TYPE_VOID_TAG,
            FFI_TYPE_UINT8_TAG,
            FFI_TYPE_SINT8_TAG,
            FFI_TYPE_UINT16_TAG,
            FFI_TYPE_SINT16_TAG,
            FFI_TYPE_UINT32_TAG,
            FFI_TYPE_SINT32_TAG,
            FFI_TYPE_UINT64_TAG,
            FFI_TYPE_SINT64_TAG,
            FFI_TYPE_FLOAT_TAG,
            FFI_TYPE_DOUBLE_TAG,
            FFI_TYPE_POINTER_TAG,
        ] {
            mem.write_i16(node + tag_off, tag.cast_signed());
            assert!(compute_and_decode_ffi_type(&mem, node, 0).is_some());
        }
        mem.write_i16(node + tag_off, 999);
        assert!(compute_and_decode_ffi_type(&mem, node, 0).is_none());
        mem.write_i16(node + tag_off, FFI_TYPE_STRUCT_TAG.cast_signed());
        assert!(write_usize_to_mem(&mem, node + elems_off, 0).is_some());
        assert!(compute_and_decode_ffi_type(&mem, node, 0).is_none());

        // Struct exceeding MAX_FFI_STRUCT_FIELDS returns None.
        let big_elems = mem
            .allocate((MAX_FFI_STRUCT_FIELDS + 2) * size_of::<usize>())
            .expect("big elems");
        let u8_addr = usize::try_from(static_ffi_type_addr(&FFI_TYPE_UINT8_DESC)).expect("u8");
        for i in 0..=MAX_FFI_STRUCT_FIELDS {
            let off = i64::try_from(i).expect("i") * ptr_size;
            let _ = write_usize_to_mem(&mem, big_elems + off, u8_addr);
        }
        let _ = write_usize_to_mem(
            &mem,
            node + elems_off,
            usize::try_from(big_elems).expect("addr"),
        );
        assert!(compute_and_decode_ffi_type(&mem, node, 0).is_none());
    }
}
