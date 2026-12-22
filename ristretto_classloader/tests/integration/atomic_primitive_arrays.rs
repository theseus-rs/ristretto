//! Regression and concurrency tests for atomic primitive array operations (`raw_ops` & `array_ops`).
#![expect(
    unsafe_code,
    clippy::panic_in_result_fn,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    reason = "directly exercises unsafe raw_ops primitive array fast paths under concurrency"
)]

use ristretto_classloader::gc_object::{
    flat_read_byte_elem_raw, flat_read_prim_elem_raw, flat_write_byte_elem_raw,
    flat_write_prim_elem_raw,
};
use ristretto_classloader::{FastArrayAccess, GcObject, Result};
use ristretto_gc::{
    GarbageCollector, TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY,
    TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY,
    TYPE_ID_SHORT_ARRAY,
};

#[test]
fn raw_prim_and_byte_accessors_round_trip_all_types() -> Result<()> {
    let gc = GarbageCollector::new();

    let bools = GcObject::try_from_primitive_slice(&gc, TYPE_ID_BOOLEAN_ARRAY, &[0u8; 4])?;
    let bytes = GcObject::try_from_primitive_slice(&gc, TYPE_ID_BYTE_ARRAY, &[0i8; 4])?;
    let chars = GcObject::try_from_primitive_slice(&gc, TYPE_ID_CHAR_ARRAY, &[0u16; 4])?;
    let shorts = GcObject::try_from_primitive_slice(&gc, TYPE_ID_SHORT_ARRAY, &[0i16; 4])?;
    let ints = GcObject::try_from_primitive_slice(&gc, TYPE_ID_INT_ARRAY, &[0i32; 4])?;
    let longs = GcObject::try_from_primitive_slice(&gc, TYPE_ID_LONG_ARRAY, &[0i64; 4])?;
    let floats = GcObject::try_from_primitive_slice(&gc, TYPE_ID_FLOAT_ARRAY, &[0.0f32; 4])?;
    let doubles = GcObject::try_from_primitive_slice(&gc, TYPE_ID_DOUBLE_ARRAY, &[0.0f64; 4])?;

    // SAFETY: every `GcObject` is rooted and live for the duration of this test.
    unsafe {
        assert!(matches!(
            flat_write_byte_elem_raw(bools.heap_ref(), 1, 0xFF),
            FastArrayAccess::Ok(())
        ));
        assert!(matches!(
            flat_read_byte_elem_raw(bools.heap_ref(), 1),
            FastArrayAccess::Ok(1)
        ));

        assert!(matches!(
            flat_write_byte_elem_raw(bytes.heap_ref(), 2, -42),
            FastArrayAccess::Ok(())
        ));
        assert!(matches!(
            flat_read_byte_elem_raw(bytes.heap_ref(), 2),
            FastArrayAccess::Ok(-42)
        ));

        assert!(matches!(
            flat_write_prim_elem_raw::<u16>(chars.heap_ref(), TYPE_ID_CHAR_ARRAY, 3, 0xBEEF),
            FastArrayAccess::Ok(())
        ));
        assert!(matches!(
            flat_read_prim_elem_raw::<u16>(chars.heap_ref(), TYPE_ID_CHAR_ARRAY, 3),
            FastArrayAccess::Ok(0xBEEF)
        ));

        assert!(matches!(
            flat_write_prim_elem_raw::<i16>(shorts.heap_ref(), TYPE_ID_SHORT_ARRAY, 1, -12345),
            FastArrayAccess::Ok(())
        ));
        assert!(matches!(
            flat_read_prim_elem_raw::<i16>(shorts.heap_ref(), TYPE_ID_SHORT_ARRAY, 1),
            FastArrayAccess::Ok(-12345)
        ));

        assert!(matches!(
            flat_write_prim_elem_raw::<i32>(ints.heap_ref(), TYPE_ID_INT_ARRAY, 2, 0x1234_5678),
            FastArrayAccess::Ok(())
        ));
        assert!(matches!(
            flat_read_prim_elem_raw::<i32>(ints.heap_ref(), TYPE_ID_INT_ARRAY, 2),
            FastArrayAccess::Ok(0x1234_5678)
        ));

        assert!(matches!(
            flat_write_prim_elem_raw::<i64>(
                longs.heap_ref(),
                TYPE_ID_LONG_ARRAY,
                0,
                0x0123_4567_89AB_CDEF
            ),
            FastArrayAccess::Ok(())
        ));
        assert!(matches!(
            flat_read_prim_elem_raw::<i64>(longs.heap_ref(), TYPE_ID_LONG_ARRAY, 0),
            FastArrayAccess::Ok(0x0123_4567_89AB_CDEF)
        ));

        let f_nan = f32::from_bits(0x7FC1_2345);
        assert!(matches!(
            flat_write_prim_elem_raw::<f32>(floats.heap_ref(), TYPE_ID_FLOAT_ARRAY, 1, f_nan),
            FastArrayAccess::Ok(())
        ));
        match flat_read_prim_elem_raw::<f32>(floats.heap_ref(), TYPE_ID_FLOAT_ARRAY, 1) {
            FastArrayAccess::Ok(v) => assert_eq!(v.to_bits(), f_nan.to_bits()),
            other => panic!("unexpected float access result: {other:?}"),
        }

        let d_nan = f64::from_bits(0x7FF8_1234_5678_9ABC);
        assert!(matches!(
            flat_write_prim_elem_raw::<f64>(doubles.heap_ref(), TYPE_ID_DOUBLE_ARRAY, 2, d_nan),
            FastArrayAccess::Ok(())
        ));
        match flat_read_prim_elem_raw::<f64>(doubles.heap_ref(), TYPE_ID_DOUBLE_ARRAY, 2) {
            FastArrayAccess::Ok(v) => assert_eq!(v.to_bits(), d_nan.to_bits()),
            other => panic!("unexpected double access result: {other:?}"),
        }
    }
    Ok(())
}

#[test]
fn atomic_arraycopy_handles_all_widths_alignments_and_overlaps() -> Result<()> {
    let gc = GarbageCollector::new();

    // 1-byte (`byte[]`): test aligned, same-mod-8, different-mod-8, and overlapping fwd/bwd.
    for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 23, 33, 64] {
        for (src_pos, dst_pos) in [(0, 0), (1, 9), (1, 4), (3, 1), (0, 5), (5, 0), (2, 10)] {
            let total = len + src_pos.max(dst_pos) + 4;
            let initial: Vec<i8> = (0..total).map(|i| ((i * 7 + 3) & 0x7F) as i8).collect();
            let src = GcObject::try_from_primitive_slice(&gc, TYPE_ID_BYTE_ARRAY, &initial)?;
            let dst =
                GcObject::try_from_primitive_slice(&gc, TYPE_ID_BYTE_ARRAY, &vec![0i8; total])?;
            src.arraycopy_to(src_pos, &dst, dst_pos, len)?;
            let mut expected = vec![0i8; total];
            expected[dst_pos..dst_pos + len].copy_from_slice(&initial[src_pos..src_pos + len]);
            assert_eq!(
                &*dst.as_prim_slice::<i8>(TYPE_ID_BYTE_ARRAY, "[B")?,
                expected.as_slice()
            );

            // Overlapping same-array copy (both forward and backward).
            let same = GcObject::try_from_primitive_slice(&gc, TYPE_ID_BYTE_ARRAY, &initial)?;
            same.arraycopy_to(src_pos, &same, dst_pos, len)?;
            let mut expected_same = initial;
            expected_same.copy_within(src_pos..src_pos + len, dst_pos);
            assert_eq!(
                &*same.as_prim_slice::<i8>(TYPE_ID_BYTE_ARRAY, "[B")?,
                expected_same.as_slice()
            );
        }
    }

    // 2-byte (`short[]`), 4-byte (`int[]`), 8-byte (`long[]`) overlapping & unaligned tests.
    let shorts_init: Vec<i16> = (0..40).map(|i| (i * 111 - 500) as i16).collect();
    for (src_pos, dst_pos, len) in [(1, 5, 25), (5, 1, 25), (0, 3, 19), (2, 6, 17)] {
        let same = GcObject::try_from_primitive_slice(&gc, TYPE_ID_SHORT_ARRAY, &shorts_init)?;
        same.arraycopy_to(src_pos, &same, dst_pos, len)?;
        let mut expected = shorts_init.clone();
        expected.copy_within(src_pos..src_pos + len, dst_pos);
        assert_eq!(
            &*same.as_prim_slice::<i16>(TYPE_ID_SHORT_ARRAY, "[S")?,
            expected.as_slice()
        );
    }

    let ints_init: Vec<i32> = (0..40).map(|i| i * 1000 - 20_000).collect();
    for (src_pos, dst_pos, len) in [(1, 3, 21), (3, 1, 21), (0, 2, 15), (1, 2, 18)] {
        let same = GcObject::try_from_primitive_slice(&gc, TYPE_ID_INT_ARRAY, &ints_init)?;
        same.arraycopy_to(src_pos, &same, dst_pos, len)?;
        let mut expected = ints_init.clone();
        expected.copy_within(src_pos..src_pos + len, dst_pos);
        assert_eq!(
            &*same.as_prim_slice::<i32>(TYPE_ID_INT_ARRAY, "[I")?,
            expected.as_slice()
        );
    }

    let longs_init: Vec<i64> = (0..32).map(|i| i64::from(i) * 0x0101_0101_0101).collect();
    for (src_pos, dst_pos, len) in [(0, 4, 20), (4, 0, 20), (1, 2, 15)] {
        let same = GcObject::try_from_primitive_slice(&gc, TYPE_ID_LONG_ARRAY, &longs_init)?;
        same.arraycopy_to(src_pos, &same, dst_pos, len)?;
        let mut expected = longs_init.clone();
        expected.copy_within(src_pos..src_pos + len, dst_pos);
        assert_eq!(
            &*same.as_prim_slice::<i64>(TYPE_ID_LONG_ARRAY, "[J")?,
            expected.as_slice()
        );
    }
    Ok(())
}

#[test]
#[cfg(not(target_family = "wasm"))]
fn concurrent_primitive_array_reads_writes_and_arraycopy_are_race_free() -> Result<()> {
    let gc = GarbageCollector::new();
    let shared_bytes = GcObject::try_from_primitive_slice(&gc, TYPE_ID_BYTE_ARRAY, &[0i8; 128])?;
    let shared_ints = GcObject::try_from_primitive_slice(&gc, TYPE_ID_INT_ARRAY, &[0i32; 64])?;
    let shared_longs = GcObject::try_from_primitive_slice(&gc, TYPE_ID_LONG_ARRAY, &[0i64; 32])?;

    std::thread::scope(|scope| {
        for tid in 0..4i32 {
            let bytes = shared_bytes.rooted_clone();
            let ints = shared_ints.rooted_clone();
            let longs = shared_longs.rooted_clone();
            scope.spawn(move || {
                for iter in 0..1_000i32 {
                    let b_idx = (tid * 13 + iter) % 128;
                    let i_idx = (tid * 7 + iter) % 64;
                    let l_idx = (tid * 5 + iter) % 32;
                    // SAFETY: `bytes`, `ints`, and `longs` are rooted `GcObject` clones.
                    unsafe {
                        let _ = flat_write_byte_elem_raw(bytes.heap_ref(), b_idx, iter);
                        let _ = flat_read_byte_elem_raw(bytes.heap_ref(), (b_idx + 1) % 128);
                        let _ = flat_write_prim_elem_raw::<i32>(
                            ints.heap_ref(),
                            TYPE_ID_INT_ARRAY,
                            i_idx,
                            iter,
                        );
                        let _ = flat_read_prim_elem_raw::<i32>(
                            ints.heap_ref(),
                            TYPE_ID_INT_ARRAY,
                            (i_idx + 1) % 64,
                        );
                        let _ = flat_write_prim_elem_raw::<i64>(
                            longs.heap_ref(),
                            TYPE_ID_LONG_ARRAY,
                            l_idx,
                            i64::from(iter),
                        );
                        let _ = flat_read_prim_elem_raw::<i64>(
                            longs.heap_ref(),
                            TYPE_ID_LONG_ARRAY,
                            (l_idx + 1) % 32,
                        );
                    }
                    if iter % 10 == 0 {
                        bytes
                            .arraycopy_to(1, &bytes, 9, 48)
                            .expect("byte arraycopy");
                        ints.arraycopy_to(1, &ints, 5, 24).expect("int arraycopy");
                        longs
                            .arraycopy_to(4, &longs, 1, 16)
                            .expect("long arraycopy");
                        let _ = bytes.compare_exchange_bytes(3, [0u8; 4], [1u8; 4]);
                    }
                }
            });
        }
    });
    Ok(())
}
