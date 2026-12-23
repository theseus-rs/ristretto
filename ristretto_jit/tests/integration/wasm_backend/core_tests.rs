use super::{
    CTX_ADDR, EXC_AIOOBE, EXC_ARITH, JIT_STACK_BASE, TEST_HEAP_ABI, TLAB_BLOCK_BASE, TLAB_START,
    TierInliner, WasmHarness, make_single_method_class,
};
use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    AbiLayout, FastCompiler, FastFieldKind, FastJitContext, InlineCalleeCallback, InlineProvider,
    ResolvedAllocInfo, ResolvedFieldLayout, ResolvedInstanceField,
};

#[test]
fn primitives_and_edge_cases_tier1_and_tier2() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        let inliner = TierInliner(tier2);

        // 1. idiv / irem including MIN_VALUE / -1 and divide-by-zero throw
        let cf_div = make_single_method_class(
            "DivRem",
            "div",
            "(II)I",
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_div = h.compile_and_install(&cf_div, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call2(&f_div, 100, 7) as i32, 14);
        assert_eq!(h.call2(&f_div, i64::from(i32::MIN), -1) as i32, i32::MIN);
        assert_eq!(h.pending_exception(), 0);
        let _ = h.call2(&f_div, 42, 0);
        assert_eq!(h.pending_exception(), EXC_ARITH);
        assert_eq!(h.store.data().arith_count, 1);

        let cf_rem = make_single_method_class(
            "DivRem",
            "rem",
            "(II)I",
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Irem,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_rem = h.compile_and_install(&cf_rem, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call2(&f_rem, -100, 7) as i32, -2);
        assert_eq!(h.call2(&f_rem, i64::from(i32::MIN), -1) as i32, 0);

        // 2. Long div/rem + lcmp + shifts
        let cf_ldiv = make_single_method_class(
            "LongOps",
            "ldiv",
            "(JJ)J",
            vec![
                Instruction::Lload_0,
                Instruction::Lload_2,
                Instruction::Ldiv,
                Instruction::Lreturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_ldiv = h.compile_and_install(&cf_ldiv, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call2(&f_ldiv, i64::MIN, -1), i64::MIN);
        assert_eq!(h.call2(&f_ldiv, 1_000_000_000_000, -3), -333_333_333_333);

        let cf_lshift = make_single_method_class(
            "LongOps",
            "shifts",
            "(JI)J",
            vec![
                Instruction::Lload_0,
                Instruction::Iload_2,
                Instruction::Lshl,
                Instruction::Iload_2,
                Instruction::Lushr,
                Instruction::Lreturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_lshift = h.compile_and_install(&cf_lshift, 0, &inliner);
        h.reset_ctx();
        assert_eq!(
            h.call2(&f_lshift, -1i64, 65), // shift & 63 == 1
            ((-1i64).wrapping_shl(1) as u64 >> 1) as i64
        );

        // 3. Double math, drem helper, dcmpg/dcmpl NaN, d2i saturation
        let cf_fp = make_single_method_class(
            "FpOps",
            "dremAdd",
            "(DD)D",
            vec![
                Instruction::Dload_0,
                Instruction::Dload_2,
                Instruction::Drem,
                Instruction::Dload_0,
                Instruction::Dadd,
                Instruction::Dreturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_fp = h.compile_and_install(&cf_fp, 0, &inliner);
        h.reset_ctx();
        let res = f64::from_bits(
            h.call2(&f_fp, 10.5f64.to_bits() as i64, 3.0f64.to_bits() as i64) as u64,
        );
        assert!((res - (10.5 % 3.0 + 10.5)).abs() < 1e-12);

        let cf_d2i = make_single_method_class(
            "FpOps",
            "d2i",
            "(D)I",
            vec![Instruction::Dload_0, Instruction::D2i, Instruction::Ireturn],
            vec![],
            |_| Ok(()),
        )?;
        let f_d2i = h.compile_and_install(&cf_d2i, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_d2i, f64::NAN.to_bits() as i64) as i32, 0);
        assert_eq!(
            h.call1(&f_d2i, f64::INFINITY.to_bits() as i64) as i32,
            i32::MAX
        );
        assert_eq!(
            h.call1(&f_d2i, f64::NEG_INFINITY.to_bits() as i64) as i32,
            i32::MIN
        );

        let cf_dcmp = make_single_method_class(
            "FpOps",
            "dcmp",
            "(DD)I",
            vec![
                Instruction::Dload_0,
                Instruction::Dload_2,
                Instruction::Dcmpg,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let f_dcmp = h.compile_and_install(&cf_dcmp, 0, &inliner);
        h.reset_ctx();
        assert_eq!(
            h.call2(&f_dcmp, f64::NAN.to_bits() as i64, 1.0f64.to_bits() as i64) as i32,
            1
        );
        assert_eq!(
            h.call2(&f_dcmp, 2.0f64.to_bits() as i64, 3.0f64.to_bits() as i64) as i32,
            -1
        );

        // 4. Math.sin + Integer.numberOfLeadingZeros intrinsics
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("Intrinsics")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let integer_cls = pool.add_class("java/lang/Integer")?;
        let clz_ref = pool.add_method_ref(integer_cls, "numberOfLeadingZeros", "(I)I")?;
        let bitcnt_ref = pool.add_method_ref(integer_cls, "bitCount", "(I)I")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("bits")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let code = vec![
            Instruction::Iload_0,
            Instruction::Invokestatic(clz_ref),
            Instruction::Iload_0,
            Instruction::Invokestatic(bitcnt_ref),
            Instruction::Iadd,
            Instruction::Ireturn,
        ];
        let max_stack = code.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 1,
                code,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf_int = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let f_bits = h.compile_and_install(&cf_int, 0, &inliner);
        h.reset_ctx();
        let v: i32 = 0x00F0_1234;
        assert_eq!(
            h.call1(&f_bits, i64::from(v)) as i32,
            (v.leading_zeros() + v.count_ones()) as i32
        );
    }
    Ok(())
}

#[test]
fn loops_switches_phi_swaps_and_rce_tier1_and_tier2() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        let inliner = TierInliner(tier2);

        // 1. Iterative Fibonacci (parallel phi swap: a, b = b, a + b)
        // Byte offsets:
        //  0: iconst_0 (1)   1: istore_1 (1)   2: iconst_1 (1)   3: istore_2 (1)
        //  4: iload_0 (1)    5: ifle +15->20 (3)
        //  8: iload_1 (1)    9: iload_2 (1)   10: iadd (1)      11: istore_3 (1)
        // 12: iload_2 (1)   13: istore_1 (1)  14: iload_3 (1)   15: istore_2 (1)
        // 16: iinc 0 -1 (3) 19: goto -15->4 (3)
        // 22: iload_1 (1)   23: ireturn (1)
        // Wait: 19 + 3 = 22 -> ifle at 5 needs +17 (5 + 17 = 22)!
        let fib_code = vec![
            Instruction::Iconst_0,    // 0 (1)
            Instruction::Istore_1,    // 1 (1)
            Instruction::Iconst_1,    // 2 (1)
            Instruction::Istore_2,    // 3 (1)
            Instruction::Iload_0,     // 4 (1)
            Instruction::Ifle(17),    // 5 (3) -> 22
            Instruction::Iload_1,     // 8 (1)
            Instruction::Iload_2,     // 9 (1)
            Instruction::Iadd,        // 10 (1)
            Instruction::Istore_3,    // 11 (1)
            Instruction::Iload_2,     // 12 (1)
            Instruction::Istore_1,    // 13 (1)
            Instruction::Iload_3,     // 14 (1)
            Instruction::Istore_2,    // 15 (1)
            Instruction::Iinc(0, -1), // 16 (3)
            Instruction::Goto(-15),   // 19 (3) -> 4
            Instruction::Iload_1,     // 22 (1)
            Instruction::Ireturn,     // 23 (1)
        ];
        let cf_fib =
            make_single_method_class("Loops", "fib", "(I)I", fib_code, vec![], |_| Ok(()))?;
        let f_fib = h.compile_and_install(&cf_fib, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_fib, 0) as i32, 0);
        assert_eq!(h.call1(&f_fib, 1) as i32, 1);
        assert_eq!(h.call1(&f_fib, 10) as i32, 55);
        assert_eq!(h.call1(&f_fib, 20) as i32, 6765);

        // 2. tableswitch + lookupswitch
        // Byte offsets for tableswitch at byte 1 (opcode=1, 2 bytes padding to align 4 -> 4,
        // default(4) + low(4) + high(4) + 3*offsets(12) = 24 bytes -> total 1+2+24 = 27 bytes -> ends at 28!):
        //  0: iload_0 (1)
        //  1: tableswitch (27 bytes: 1..28) -> relative to byte 1:
        //     28 (+27): bipush 11 (2)  30: ireturn (1)
        //     31 (+30): bipush 22 (2)  33: ireturn (1)
        //     34 (+33): bipush 33 (2)  36: ireturn (1)
        //     37 (+36): bipush 99 (2)  39: ireturn (1)
        let tswitch_code = vec![
            Instruction::Iload_0, // 0
            Instruction::Tableswitch(Box::new(ristretto_classfile::attributes::TableSwitch {
                default: 36,
                low: -1,
                high: 1,
                offsets: vec![27, 30, 33],
            })), // 1 (27B -> 28)
            Instruction::Bipush(11), // 28
            Instruction::Ireturn, // 30
            Instruction::Bipush(22), // 31
            Instruction::Ireturn, // 33
            Instruction::Bipush(33), // 34
            Instruction::Ireturn, // 36
            Instruction::Bipush(99), // 37
            Instruction::Ireturn, // 39
        ];
        let cf_ts =
            make_single_method_class("Switches", "ts", "(I)I", tswitch_code, vec![], |_| Ok(()))?;
        let f_ts = h.compile_and_install(&cf_ts, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_ts, -1) as i32, 11);
        assert_eq!(h.call1(&f_ts, 0) as i32, 22);
        assert_eq!(h.call1(&f_ts, 1) as i32, 33);
        assert_eq!(h.call1(&f_ts, 42) as i32, 99);

        // Byte offsets for lookupswitch at byte 1: opcode(1) + pad(2) + default(4) + npairs(4) + 2*8(16) = 27 -> ends at 28!
        let mut pairs = indexmap::IndexMap::new();
        pairs.insert(-100, 27);
        pairs.insert(500, 30);
        let lswitch_code = vec![
            Instruction::Iload_0, // 0
            Instruction::Lookupswitch(Box::new(ristretto_classfile::attributes::LookupSwitch {
                default: 33,
                pairs,
            })), // 1 (27B -> 28)
            Instruction::Bipush(7), // 28
            Instruction::Ireturn, // 30
            Instruction::Bipush(77), // 31
            Instruction::Ireturn, // 33
            Instruction::Iconst_m1, // 34
            Instruction::Ireturn, // 35
        ];
        let cf_ls =
            make_single_method_class("Switches", "ls", "(I)I", lswitch_code, vec![], |_| Ok(()))?;
        let f_ls = h.compile_and_install(&cf_ls, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_ls, -100) as i32, 7);
        assert_eq!(h.call1(&f_ls, 500) as i32, 77);
        assert_eq!(h.call1(&f_ls, 0) as i32, -1);

        // 3. Counted-loop array fill & sum (exercises Tier-2 RCE versioning + egraph LICM!)
        // Byte offsets:
        //  0: iload_0 (1)          1: newarray int (2)     3: astore_1 (1)
        //  4: iconst_0 (1)         5: istore_2 (1)
        //  6: iload_2 (1)          7: iload_0 (1)          8: if_icmpge +13->21 (3)
        // 11: aload_1 (1)         12: iload_2 (1)         13: iload_2 (1)
        // 14: iastore (1)         15: iinc 2 1 (3)        18: goto -12->6 (3)
        // 21: iconst_0 (1)        22: istore_3 (1)        23: iconst_0 (1)
        // 24: istore_2 (1)
        // 25: iload_2 (1)         26: aload_1 (1)         27: arraylength (1)
        // 28: if_icmpge +15->43 (3)
        // 31: iload_3 (1)         32: aload_1 (1)         33: iload_2 (1)
        // 34: iaload (1)          35: iadd (1)            36: istore_3 (1)
        // 37: iinc 2 1 (3)        40: goto -15->25 (3)
        // 43: iload_3 (1)         44: ireturn (1)
        let arr_loop_code = vec![
            Instruction::Iload_0,                  // 0 (1)
            Instruction::Newarray(ArrayType::Int), // 1 (2)
            Instruction::Astore_1,                 // 3 (1)
            Instruction::Iconst_0,                 // 4 (1)
            Instruction::Istore_2,                 // 5 (1)
            Instruction::Iload_2,                  // 6 (1)
            Instruction::Iload_0,                  // 7 (1)
            Instruction::If_icmpge(13),            // 8 (3) -> 21
            Instruction::Aload_1,                  // 11 (1)
            Instruction::Iload_2,                  // 12 (1)
            Instruction::Iload_2,                  // 13 (1)
            Instruction::Iastore,                  // 14 (1)
            Instruction::Iinc(2, 1),               // 15 (3)
            Instruction::Goto(-12),                // 18 (3) -> 6
            Instruction::Iconst_0,                 // 21 (1)
            Instruction::Istore_3,                 // 22 (1)
            Instruction::Iconst_0,                 // 23 (1)
            Instruction::Istore_2,                 // 24 (1)
            Instruction::Iload_2,                  // 25 (1)
            Instruction::Aload_1,                  // 26 (1)
            Instruction::Arraylength,              // 27 (1)
            Instruction::If_icmpge(15),            // 28 (3) -> 43
            Instruction::Iload_3,                  // 31 (1)
            Instruction::Aload_1,                  // 32 (1)
            Instruction::Iload_2,                  // 33 (1)
            Instruction::Iaload,                   // 34 (1)
            Instruction::Iadd,                     // 35 (1)
            Instruction::Istore_3,                 // 36 (1)
            Instruction::Iinc(2, 1),               // 37 (3)
            Instruction::Goto(-15),                // 40 (3) -> 25
            Instruction::Iload_3,                  // 43 (1)
            Instruction::Ireturn,                  // 44 (1)
        ];
        let cf_rce =
            make_single_method_class("ArrLoop", "sum", "(I)I", arr_loop_code, vec![], |_| Ok(()))?;
        let f_rce = h.compile_and_install(&cf_rce, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call1(&f_rce, 100) as i32, 4950);
        assert_eq!(h.pending_exception(), 0);
        // Verify TLAB bumped cleanly and obj_start_bitmap bit (16-byte granules) was set.
        assert!(h.tlab_cursor() >= TLAB_START + 16 + 400);
        let granule_idx = (TLAB_START & TEST_HEAP_ABI.block_mask as u32) >> 4;
        let bmp_byte = h.read_u8(TLAB_BLOCK_BASE + (granule_idx >> 3));
        assert_ne!(bmp_byte & (1 << (granule_idx & 7)), 0);
    }
    Ok(())
}

#[test]
fn flat_heap_arrays_fields_and_32bit_references_tier1_and_tier2() -> Result<()> {
    struct FieldProvider {
        tier2: bool,
        new_cp: u16,
        int_cp: u16,
        ref_cp: u16,
    }
    impl InlineProvider for FieldProvider {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn is_tier2(&self) -> bool {
            self.tier2
        }
        fn resolve_alloc_info(&self, _: usize, cp_index: u16) -> Option<ResolvedAllocInfo> {
            (cp_index == self.new_cp).then(|| ResolvedAllocInfo {
                type_id: 42,
                alloc_size: 32,
                is_initialized: true,
                is_finalizable: false,
                is_reference_subclass: false,
                owner: None,
                fields: vec![
                    ResolvedFieldLayout {
                        byte_offset: 16,
                        kind: FastFieldKind::Int,
                        is_volatile: false,
                    },
                    ResolvedFieldLayout {
                        byte_offset: 20,
                        kind: FastFieldKind::Reference,
                        is_volatile: false,
                    },
                ],
            })
        }
        fn resolve_instance_field(&self, _: usize, cp_index: u16) -> Option<ResolvedInstanceField> {
            if cp_index == self.int_cp {
                Some(ResolvedInstanceField {
                    byte_offset: 16,
                    field_kind: FastFieldKind::Int,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else if cp_index == self.ref_cp {
                Some(ResolvedInstanceField {
                    byte_offset: 20,
                    field_kind: FastFieldKind::Reference,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else {
                None
            }
        }
    }

    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        // 1. Boolean[] bastore masking (& 1) vs Byte[] sign extension, plus OOB throw
        let bool_code = vec![
            Instruction::Iconst_2,                     // 0
            Instruction::Newarray(ArrayType::Boolean), // 1
            Instruction::Dup,                          // 2
            Instruction::Iconst_0,                     // 3
            Instruction::Iload_0,                      // 4: store arg0 (e.g. 5 -> masked to 1)
            Instruction::Bastore,                      // 5
            Instruction::Iconst_0,                     // 6
            Instruction::Baload,                       // 7
            Instruction::Ireturn,                      // 8
        ];
        let cf_bool = make_single_method_class(
            "ArrTypes",
            "boolMask",
            "(I)I",
            bool_code,
            vec![],
            |_| Ok(()),
        )?;
        let f_bool = h.compile_and_install(&cf_bool, 0, &TierInliner(tier2));
        h.reset_ctx();
        assert_eq!(h.call1(&f_bool, 5) as i32, 1);
        assert_eq!(h.call1(&f_bool, 4) as i32, 0);

        // OOB array read throws AIOOBE
        let oob_code = vec![
            Instruction::Iconst_2,                 // 0
            Instruction::Newarray(ArrayType::Int), // 1
            Instruction::Iload_0,                  // 2
            Instruction::Iaload,                   // 3
            Instruction::Ireturn,                  // 4
        ];
        let cf_oob =
            make_single_method_class("ArrTypes", "oob", "(I)I", oob_code, vec![], |_| Ok(()))?;
        let f_oob = h.compile_and_install(&cf_oob, 0, &TierInliner(tier2));
        h.reset_ctx();
        let _ = h.call1(&f_oob, 2);
        assert_eq!(h.pending_exception(), EXC_AIOOBE);
        assert_eq!(h.store.data().aioobe_count, 1);

        // 2. Inline `new` + 32-bit Reference `putfield`/`getfield` + card-table dirtying
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("Node")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let int_field = pool.add_field_ref(this_class, "val", "I")?;
        let ref_field = pool.add_field_ref(this_class, "next", "LNode;")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("makeAndLink")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let code = vec![
            Instruction::New(this_class),     // 0: n1
            Instruction::Astore_1,            // 1
            Instruction::Aload_1,             // 2
            Instruction::Iload_0,             // 3
            Instruction::Putfield(int_field), // 4: n1.val = arg0
            Instruction::New(this_class),     // 5: n2
            Instruction::Astore_2,            // 6
            Instruction::Aload_2,             // 7
            Instruction::Aload_1,             // 8
            Instruction::Putfield(ref_field), // 9: n2.next = n1 (4-byte ref!)
            Instruction::Aload_2,             // 10
            Instruction::Getfield(ref_field), // 11: n2.next
            Instruction::Getfield(int_field), // 12: .val
            Instruction::Ireturn,             // 13
        ];
        let max_stack = code.max_stack(&pool)?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals: 3,
                code,
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let cf_node = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let prov = FieldProvider {
            tier2,
            new_cp: this_class,
            int_cp: int_field,
            ref_cp: ref_field,
        };
        let f_node = h.compile_and_install(&cf_node, 0, &prov);
        h.reset_ctx();
        assert_eq!(h.call1(&f_node, 0x1234_5678) as i32, 0x1234_5678);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}

#[test]
fn monitors_exceptions_and_coop_yield_bypass_finally() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        let inliner = TierInliner(tier2);

        // 1. Nested inline thin-lock monitorenter / monitorexit without slow path!
        let mon_code = vec![
            Instruction::Iconst_1,                 // 0
            Instruction::Newarray(ArrayType::Int), // 1: obj
            Instruction::Astore_0,                 // 2
            Instruction::Aload_0,                  // 3
            Instruction::Monitorenter,             // 4: thin lock depth 1
            Instruction::Aload_0,                  // 5
            Instruction::Monitorenter,             // 6: re-entrant depth 2
            Instruction::Aload_0,                  // 7
            Instruction::Monitorexit,              // 8: depth 1
            Instruction::Aload_0,                  // 9
            Instruction::Monitorexit,              // 10: unlocked!
            Instruction::Bipush(55),               // 11
            Instruction::Ireturn,                  // 12
        ];
        let cf_mon =
            make_single_method_class("Monitors", "reentrant", "()I", mon_code, vec![], |_| Ok(()))?;
        let f_mon = h.compile_and_install(&cf_mon, 0, &inliner);
        h.reset_ctx();
        assert_eq!(h.call0(&f_mon) as i32, 55);
        assert_eq!(h.store.data().monitorenter_slow, 0);
        assert_eq!(h.store.data().monitorexit_slow, 0);
        // Verify mark word returned to unlocked (0) and ctx.thin_lock_obj == 0!
        assert_eq!(h.read_u64(TLAB_START), 0);
        assert_eq!(
            h.read_u64(CTX_ADDR + AbiLayout::WASM32.ctx_thin_lock_obj as u32),
            0
        );

        // 2. Intra-method try/catch catches Java throw, while COOP_YIELD_SENTINEL unwinds past `finally` (catch_type == 0)!
        // Byte offsets:
        //  0: iload_0 (1)      1: ifle +9->10 (3)
        //  4: iinc 0 -1 (3)    7: goto -7->0 (3)
        // 10: iconst_1 (1)    11: iload_1 (1)     12: idiv (1)   13: ireturn (1)
        // 14: pop (1)         15: bipush 99 (2)   17: ireturn (1)
        let try_code = vec![
            Instruction::Iload_0,     // 0 (1)
            Instruction::Ifle(9),     // 1 (3) -> 10
            Instruction::Iinc(0, -1), // 4 (3)
            Instruction::Goto(-7),    // 7 (3) -> 0
            Instruction::Iconst_1,    // 10 (1)
            Instruction::Iload_1,     // 11 (1)
            Instruction::Idiv,        // 12 (1)
            Instruction::Ireturn,     // 13 (1)
            Instruction::Pop,         // 14 (1): catch-all handler
            Instruction::Bipush(99),  // 15 (2)
            Instruction::Ireturn,     // 17 (1)
        ];
        let cf_try = make_single_method_class(
            "TryCatch",
            "run",
            "(II)I",
            try_code,
            vec![ExceptionTableEntry {
                range_pc: 0..14,
                handler_pc: 14,
                catch_type: 0,
            }],
            |_| Ok(()),
        )?;
        let f_try = h.compile_and_install(&cf_try, 0, &inliner);

        // Normal Java ArithmeticException caught by catch-all -> returns 99
        h.reset_ctx();
        assert_eq!(h.call2(&f_try, 5, 0) as i32, 99);
        assert_eq!(h.pending_exception(), 0);

        // COOP_YIELD_SENTINEL set during safepoint_poll MUST bypass catch-all (NOT return 99!)
        h.reset_ctx();
        h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 3);
        h.store.data_mut().refill_coop_budget = 3;
        h.store.data_mut().trigger_coop_yield_after_polls = Some(2);
        let ret = h.call2(&f_try, 100, 1) as i32;
        assert_ne!(
            ret, 99,
            "COOP_YIELD_SENTINEL must bypass Java catch-all handlers"
        );
        assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
        assert_eq!(h.store.data().safepoint_polls, 2);
        assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);
    }
    Ok(())
}

#[test]
fn smulhi_umulhi_and_loop_call_ic_tier2() -> Result<()> {
    let mut h = WasmHarness::new();
    // 1. Constant signed integer division & modulo for i32 and i64 -> Cranelift egraph emits
    //    `smulhi (i32)` and `smulhi (i64)`.
    {
        let cf32 = make_single_method_class(
            "Mulhi32",
            "divmod32",
            "(I)I",
            vec![
                Instruction::Iload_0,
                Instruction::Bipush(50),
                Instruction::Idiv,
                Instruction::Iload_0,
                Instruction::Bipush(50),
                Instruction::Irem,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            vec![],
            |_| Ok(()),
        )?;
        let compiled32 = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf32,
            &cf32.methods[0],
            0x2000,
            0x2001,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(true),
            false,
        )?;
        let (_, f32, _) = h.validate_and_instantiate(&compiled32.wasm_bytes);
        for x in [
            0i32,
            1,
            -1,
            49,
            50,
            51,
            -50,
            -51,
            123_456,
            -987_654,
            i32::MAX,
            i32::MIN,
        ] {
            h.reset_ctx();
            assert_eq!(h.call1(&f32, i64::from(x)) as i32, (x / 50) + (x % 50));
        }

        let mut ten_l = 0u16;
        let cf64 = make_single_method_class(
            "Mulhi64",
            "divmod64",
            "(J)J",
            vec![
                Instruction::Lload_0,
                Instruction::Ldc2_w(10),
                Instruction::Ldiv,
                Instruction::Lload_0,
                Instruction::Ldc2_w(10),
                Instruction::Lrem,
                Instruction::Ladd,
                Instruction::Lreturn,
            ],
            vec![],
            |pool| {
                ten_l = pool.add_long(10)?;
                Ok(())
            },
        )?;
        // Patch the actual constant pool index for `10L` into the instructions.
        let mut cf64 = cf64;
        if let Attribute::Code { code, .. } = &mut cf64.methods[0].attributes[0] {
            code[1] = Instruction::Ldc2_w(ten_l);
            code[4] = Instruction::Ldc2_w(ten_l);
        }
        let compiled64 = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf64,
            &cf64.methods[0],
            0x2000,
            0x2002,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(true),
            false,
        )?;
        let (_, f64, _) = h.validate_and_instantiate(&compiled64.wasm_bytes);
        for x in [
            0i64,
            1,
            -1,
            9,
            10,
            11,
            -10,
            -11,
            123_456_789_012_345,
            -987_654_321_098_765,
            i64::MAX,
            i64::MIN,
        ] {
            h.reset_ctx();
            assert_eq!(h.call1(&f64, x), (x / 10) + (x % 10));
        }
    }

    // 2. Loop with virtual CallIc inside (reproduces exact CFG of `runChaVirtual`).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("LoopCallTest")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("runLoop")?;
        let desc_idx = pool.add_utf8("(LBase;I)J")?;
        let base_cls = pool.add_class("Base")?;
        let compute_mr = pool.add_method_ref(base_cls, "compute", "(I)I")?;
        let code = vec![
            Instruction::Lconst_0,
            Instruction::Lstore_2,
            Instruction::Iconst_0,
            Instruction::Istore(4),
            Instruction::Iload(4),
            Instruction::Iload_1,
            Instruction::If_icmpge(19),
            Instruction::Lload_2,
            Instruction::Aload_0,
            Instruction::Iload(4),
            Instruction::Invokevirtual(compute_mr),
            Instruction::I2l,
            Instruction::Ladd,
            Instruction::Lstore_2,
            Instruction::Iinc(4, 1),
            Instruction::Goto(-19),
            Instruction::Lload_2,
            Instruction::Lreturn,
        ];
        let max_stack = code.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = code.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let cf = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x2010,
            0x2011,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(true),
            false,
        )?;
        let _ = h.validate_and_instantiate(&compiled.wasm_bytes);
    }
    Ok(())
}
