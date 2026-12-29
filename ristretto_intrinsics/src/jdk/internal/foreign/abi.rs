pub mod fallback;
pub(crate) mod native_call;
pub mod nativeentrypoint;
pub mod programmableinvoker;
pub mod programmableupcallhandler;
pub mod upcalllinker;
pub mod upcallstubs;

/// Internal fuzzing entry points for FFM ABI descriptor validation, register mapping, value
/// encoding/decoding, and fallback `ffi_type` layout decoding.
#[doc(hidden)]
pub mod fuzz {
    #[cfg(not(target_family = "wasm"))]
    use super::native_call::{UpcallFrame, write_upcall_return_values};
    use super::native_call::{
        decode_value_from_u64, decode_value_from_vec16, encode_value_u64, encode_value_vec16,
        map_in_gpr_slot, map_out_gpr_slot,
    };
    use super::nativeentrypoint::{
        AbiDescriptor, DowncallStub, MethodTypeDescriptor, VMStorageDescriptor, validate_stub,
    };
    use ristretto_classloader::Value;

    /// Fuzzes the fallback binary `ffi_type` struct layout decoder on arbitrary bytes.
    #[must_use]
    pub fn fuzz_ffi_type_decode(data: &[u8]) -> bool {
        super::fallback::libfallback::fuzz_ffi_type_decode(data)
    }

    const JAVA_TYPES: [&str; 11] = [
        "void",
        "boolean",
        "byte",
        "short",
        "char",
        "int",
        "long",
        "float",
        "double",
        "java.lang.Object",
        "java.lang.String",
    ];

    struct ByteCursor<'a> {
        rest: &'a [u8],
    }

    impl<'a> ByteCursor<'a> {
        const fn new(data: &'a [u8]) -> Self {
            Self { rest: data }
        }

        fn read_u8(&mut self) -> u8 {
            if let Some((&b, tail)) = self.rest.split_first() {
                self.rest = tail;
                b
            } else {
                0
            }
        }

        fn read_i32(&mut self) -> i32 {
            let bytes = [
                self.read_u8(),
                self.read_u8(),
                self.read_u8(),
                self.read_u8(),
            ];
            i32::from_le_bytes(bytes)
        }

        fn read_u64(&mut self) -> u64 {
            let mut bytes = [0u8; 8];
            for slot in &mut bytes {
                *slot = self.read_u8();
            }
            u64::from_le_bytes(bytes)
        }

        fn read_storage(&mut self) -> VMStorageDescriptor {
            let storage_type = self.read_u8().cast_signed();
            let seg = i16::from_le_bytes([self.read_u8(), self.read_u8()]);
            let idx = self.read_i32();
            VMStorageDescriptor {
                storage_type,
                segment_mask_or_size: seg,
                index_or_offset: idx,
            }
        }
    }

    fn build_fuzz_stub(
        cursor: &mut ByteCursor<'_>,
        flags: u8,
    ) -> (DowncallStub, Vec<VMStorageDescriptor>) {
        let param_count = usize::from(cursor.read_u8() & 0x0F);
        let arg_move_count = usize::from(cursor.read_u8() & 0x0F);
        let ret_move_count = usize::from(cursor.read_u8() & 0x07);

        let mut parameters = Vec::with_capacity(param_count);
        for _ in 0..param_count {
            let ty_sel = usize::from(cursor.read_u8());
            let ty = JAVA_TYPES
                .get(ty_sel % JAVA_TYPES.len())
                .copied()
                .unwrap_or("long");
            parameters.push(ty.to_string());
        }
        let ret_ty_sel = usize::from(cursor.read_u8());
        let return_type = JAVA_TYPES
            .get(ret_ty_sel % JAVA_TYPES.len())
            .copied()
            .unwrap_or("void")
            .to_string();

        let mut argument_moves = Vec::with_capacity(arg_move_count);
        for _ in 0..arg_move_count {
            if cursor.read_u8().trailing_zeros() >= 3 {
                argument_moves.push(None);
            } else {
                let s = cursor.read_storage();
                let _ = map_in_gpr_slot(s.index_or_offset);
                argument_moves.push(Some(s));
            }
        }

        let mut return_moves = Vec::with_capacity(ret_move_count);
        let mut non_null_ret_regs = Vec::with_capacity(ret_move_count);
        for _ in 0..ret_move_count {
            if cursor.read_u8().trailing_zeros() >= 3 {
                return_moves.push(None);
            } else {
                let s = cursor.read_storage();
                let _ = map_out_gpr_slot(s.index_or_offset);
                return_moves.push(Some(s));
                non_null_ret_regs.push(s);
            }
        }

        let scratch1 = cursor.read_storage();
        let scratch2 = cursor.read_storage();
        let stack_alignment = cursor.read_i32();
        let shadow_space = cursor.read_i32();
        let captured_state_mask = cursor.read_i32();
        let stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters,
                return_type,
            },
            abi: AbiDescriptor {
                architecture: "fuzz/Architecture".to_string(),
                input_storage: Vec::new(),
                output_storage: Vec::new(),
                volatile_storage: Vec::new(),
                stack_alignment,
                shadow_space,
                scratch1,
                scratch2,
                target_addr_storage: None,
                ret_buf_addr_storage: None,
                captured_state_storage: None,
            },
            argument_moves,
            return_moves,
            needs_return_buffer: (flags & 0x04) != 0,
            captured_state_mask,
            needs_transition: (flags & 0x08) != 0,
        };
        (stub, non_null_ret_regs)
    }

    /// Fuzzes `NativeEntryPoint` downcall stub validation, register slot mapping, primitive
    /// register value encoding/decoding, and upcall return-buffer marshalling on arbitrary bytes.
    #[must_use]
    pub fn fuzz_abi_descriptors(data: &[u8]) -> bool {
        let mut cursor = ByteCursor::new(data);

        let flags = cursor.read_u8();
        let java_major = match flags & 0x03 {
            0 => 17u16,
            1 => 21u16,
            2 => 25u16,
            _ => u16::from(cursor.read_u8()),
        };
        let (stub, non_null_ret_regs) = build_fuzz_stub(&mut cursor, flags);
        let _ = validate_stub(&stub, java_major);

        // Exercise primitive GPR and vector register encoding/decoding across all Java types.
        let word = cursor.read_u64();
        let mut vec16 = [0u8; 16];
        for slot in &mut vec16 {
            *slot = cursor.read_u8();
        }
        for java_type in JAVA_TYPES {
            if let Ok(Some(val)) = decode_value_from_u64(word, java_type) {
                let _ = encode_value_u64(&val, java_type);
                let _ = encode_value_vec16(&val, java_type);
            }
            if let Ok(Some(val)) = decode_value_from_vec16(&vec16, java_type) {
                let _ = encode_value_u64(&val, java_type);
                let _ = encode_value_vec16(&val, java_type);
            }
        }
        let trailing = cursor.rest;
        // Also test unknown type strings derived directly from remaining fuzz bytes.
        if let Ok(unknown_type) = std::str::from_utf8(trailing) {
            let _ = decode_value_from_u64(word, unknown_type);
            let _ = decode_value_from_vec16(&vec16, unknown_type);
            let _ = encode_value_u64(&Value::Long(word.cast_signed()), unknown_type);
        }

        #[cfg(not(target_family = "wasm"))]
        {
            let mut upcall_frame = UpcallFrame::default();
            let return_type = &stub.method_type.return_type;
            let decoded_ret = decode_value_from_u64(word, return_type).ok().flatten();
            write_upcall_return_values(
                &mut upcall_frame,
                &non_null_ret_regs,
                return_type,
                stub.needs_return_buffer,
                trailing,
                decoded_ret,
            );
        }
        #[cfg(target_family = "wasm")]
        let _ = non_null_ret_regs;

        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fuzz_abi_descriptors_handles_edge_inputs() {
            assert!(fuzz_abi_descriptors(&[]));
            assert!(fuzz_abi_descriptors(&[0xFF; 96]));
            assert!(fuzz_abi_descriptors(b"\x06\x04\x04\x03custom_type_name"));
            // Cover java_major=21 (flags&3==1), non-null return moves, and UTF-8 trailing type.
            let mut rich = vec![0x01, 0x02, 0x02, 0x02, 0x01, 0x02, 0x03];
            rich.resize(80, 0x01);
            rich.extend_from_slice(b"custom_type");
            assert!(fuzz_abi_descriptors(&rich));
            let mut non_utf8 = vec![0x02; 80];
            non_utf8.extend_from_slice(&[0xFF, 0xFE]);
            assert!(fuzz_abi_descriptors(&non_utf8));
        }

        #[test]
        fn fuzz_ffi_type_decode_handles_all_tags_and_graph_edges() {
            assert!(fuzz_ffi_type_decode(&[]));
            // Exercise every tag selector (0..=15) as root node and as struct elements.
            for tag_sel in 0u8..16 {
                let mut data = vec![0x03, tag_sel, 2];
                for slot in 0u8..8 {
                    data.push((tag_sel.wrapping_add(slot)) % 16);
                    data.push(slot);
                }
                // Second node: null elements_ptr; third node: usize::MAX elements_ptr.
                data.extend_from_slice(&[12, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
                data.extend_from_slice(&[12, 1, 13, 0, 14, 1, 15, 2, 0, 0]);
                // Trailing bytes for `raw_probe != 0`.
                data.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
                assert!(fuzz_ffi_type_decode(&data));
            }
            // Struct root containing all 12 primitive static descriptors + cyclic self-edge.
            let mut struct_data = vec![0x02, 12, 2, 1, 2, 3, 4, 5, 6, 7, 8];
            struct_data.extend_from_slice(&[12, 2, 9, 10, 11, 12, 13, 0, 14, 1, 15, 2, 0x80, 0]);
            struct_data.extend_from_slice(&[0x01, 0x02]);
            assert!(fuzz_ffi_type_decode(&struct_data));
        }
    }
}
