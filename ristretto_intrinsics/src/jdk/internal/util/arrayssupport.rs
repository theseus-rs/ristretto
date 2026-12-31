//! Native Rust intrinsic for `jdk.internal.util.ArraysSupport.vectorizedMismatch`
//! (`HotSpot` `@IntrinsicCandidate`), comparing primitive arrays and off-heap memory regions
//! 8 bytes at a time.

use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[inline]
fn slice_mismatch_byte(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (Some(sa), Some(sb)) = (a.get(..len), b.get(..len)) else {
        return None;
    };
    let (ca, ra) = sa.as_chunks::<8>();
    let (cb, rb) = sb.as_chunks::<8>();
    let mut i = 0usize;
    for (&arr_a, &arr_b) in ca.iter().zip(cb.iter()) {
        let wa = u64::from_ne_bytes(arr_a);
        let wb = u64::from_ne_bytes(arr_b);
        if wa != wb {
            let diff = wa ^ wb;
            let delta = if cfg!(target_endian = "big") {
                (diff.leading_zeros() / 8) as usize
            } else {
                (diff.trailing_zeros() / 8) as usize
            };
            return Some(i + delta);
        }
        i += 8;
    }
    for (&ba, &bb) in ra.iter().zip(rb.iter()) {
        if ba != bb {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
fn vectorized_mismatch_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    a: Option<BorrowedObject<'_>>,
    a_offset: i64,
    b: Option<BorrowedObject<'_>>,
    b_offset: i64,
    length: i32,
    log2_array_index_scale: i32,
) -> Result<i32> {
    const CHUNK_BYTES: usize = 64 * 1024;
    if length <= 0 {
        return Ok(-1);
    }
    let scale = u32::try_from(log2_array_index_scale).unwrap_or(0).min(3);
    let len_usize = usize::try_from(length).unwrap_or(0);
    let Some(total_bytes) = len_usize.checked_shl(scale) else {
        return Err(ristretto_types::Error::InternalError(format!(
            "ArraysSupport.vectorizedMismatch byte length overflow: length={length}, log2_scale={log2_array_index_scale}"
        )));
    };

    // Fast path: two heap primitive arrays (zero allocations, 8-byte word compare).
    if let (Some(a_obj), Some(b_obj)) = (a, b)
        && let (Ok(a_off), Ok(b_off)) = (usize::try_from(a_offset), usize::try_from(b_offset))
        && let Some(mismatch) =
            a_obj.compare_primitive_bytes_mismatch(a_off, b_obj, b_off, total_bytes)
    {
        return Ok(match mismatch {
            None => -1,
            Some(byte_idx) => i32::try_from(byte_idx >> scale).unwrap_or(i32::MAX),
        });
    }

    // General path: off-heap managed/foreign native memory (`a == None` or `b == None`) or mixed
    // heap/off-heap. Read in bounded chunks so large regions never exceed allocation caps and
    // early mismatches terminate without copying the full range.
    let vm = thread.vm()?;
    let native_mem = vm.native_memory();
    let a_heap_off = if a.is_some() {
        Some(usize::try_from(a_offset).map_err(|_| {
            ristretto_types::Error::InternalError(format!(
                "Invalid negative heap offset in ArraysSupport.vectorizedMismatch: {a_offset}"
            ))
        })?)
    } else {
        None
    };
    let b_heap_off = if b.is_some() {
        Some(usize::try_from(b_offset).map_err(|_| {
            ristretto_types::Error::InternalError(format!(
                "Invalid negative heap offset in ArraysSupport.vectorizedMismatch: {b_offset}"
            ))
        })?)
    } else {
        None
    };

    let read_chunk = |obj: Option<BorrowedObject<'_>>,
                      heap_off: Option<usize>,
                      raw_off: i64,
                      chunk_off: usize,
                      chunk_len: usize|
     -> Result<Vec<u8>> {
        let bytes = if let Some(heap_obj) = obj {
            let off = heap_off
                .and_then(|base| base.checked_add(chunk_off))
                .ok_or_else(|| {
                    ristretto_types::Error::InternalError(
                        "Heap offset overflow in ArraysSupport.vectorizedMismatch".to_string(),
                    )
                })?;
            heap_obj
                .read_primitive_bytes_vec(off, chunk_len)
                .ok_or_else(|| {
                    ristretto_types::Error::InternalError(format!(
                        "Out-of-bounds or non-primitive array read in ArraysSupport.vectorizedMismatch at offset {off} (len {chunk_len})"
                    ))
                })?
        } else {
            let delta = i64::try_from(chunk_off).map_err(|_| {
                ristretto_types::Error::InternalError(
                    "Native offset overflow in ArraysSupport.vectorizedMismatch".to_string(),
                )
            })?;
            let addr = raw_off.checked_add(delta).ok_or_else(|| {
                ristretto_types::Error::InternalError(
                    "Native address overflow in ArraysSupport.vectorizedMismatch".to_string(),
                )
            })?;
            crate::foreign_memory::read_bytes(native_mem, addr, chunk_len)?
        };
        if bytes.len() != chunk_len {
            return Err(ristretto_types::Error::InternalError(format!(
                "Short memory read in ArraysSupport.vectorizedMismatch: expected {chunk_len} bytes, got {}",
                bytes.len()
            )));
        }
        Ok(bytes)
    };

    let mut chunk_off = 0usize;
    while chunk_off < total_bytes {
        let chunk_len = (total_bytes - chunk_off).min(CHUNK_BYTES);
        let a_bytes = read_chunk(a, a_heap_off, a_offset, chunk_off, chunk_len)?;
        let b_bytes = read_chunk(b, b_heap_off, b_offset, chunk_off, chunk_len)?;
        if let Some(local_idx) = slice_mismatch_byte(&a_bytes, &b_bytes) {
            return Ok(i32::try_from((chunk_off + local_idx) >> scale).unwrap_or(i32::MAX));
        }
        chunk_off += chunk_len;
    }
    Ok(-1)
}

/// Zero-refcount synchronous fast path for
/// `jdk/internal/util/ArraysSupport.vectorizedMismatch(Ljava/lang/Object;JLjava/lang/Object;JII)I`.
///
/// # Errors
/// Returns an error if the VM cannot be accessed on off-heap fallback.
pub fn vectorized_mismatch_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(a),
        BorrowedValue::Long(a_offset),
        BorrowedValue::Object(b),
        BorrowedValue::Long(b_offset),
        BorrowedValue::Int(length),
        BorrowedValue::Int(log2_scale),
    ] = *args
    else {
        return Ok(None);
    };
    let res = vectorized_mismatch_impl(thread, a, a_offset, b, b_offset, length, log2_scale)?;
    Ok(Some(BorrowedReturn::Int(res)))
}

#[intrinsic_method(
    "jdk/internal/util/ArraysSupport.vectorizedMismatch(Ljava/lang/Object;JLjava/lang/Object;JII)I",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = vectorized_mismatch_fast
)]
pub fn vectorized_mismatch<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let log2_scale = parameters.pop_int()?;
    let length = parameters.pop_int()?;
    let b_offset = parameters.pop_long()?;
    let b = parameters.pop_reference()?;
    let a_offset = parameters.pop_long()?;
    let a = parameters.pop_reference()?;
    let res = vectorized_mismatch_impl(
        &thread,
        a.as_ref().map(BorrowedObject::from_gc_object),
        a_offset,
        b.as_ref().map(BorrowedObject::from_gc_object),
        b_offset,
        length,
        log2_scale,
    )?;
    Ok(Some(Value::Int(res)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_vectorized_mismatch_byte_and_int_arrays() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();

        let a_bytes: Vec<i8> = (0i8..32).collect();
        let mut b_bytes = a_bytes.clone();
        let a_val = Value::new_object(gc, Reference::from(a_bytes));
        let b_val = Value::new_object(gc, Reference::from(b_bytes.clone()));
        let same = vectorized_mismatch(
            thread.clone(),
            Parameters::new(vec![
                a_val.clone(),
                Value::Long(0),
                b_val,
                Value::Long(0),
                Value::Int(32),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(same, Some(Value::Int(-1)));

        if let Some(slot) = b_bytes.get_mut(19) {
            *slot = 99;
        }
        let b_diff = Value::new_object(gc, Reference::from(b_bytes));
        let diff = vectorized_mismatch(
            thread.clone(),
            Parameters::new(vec![
                a_val,
                Value::Long(0),
                b_diff,
                Value::Long(0),
                Value::Int(32),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(diff, Some(Value::Int(19)));

        // Verify int[] with log2_scale = 2 and non-zero offsets.
        let a_ints = Value::new_object(gc, Reference::from(vec![10i32, 20, 30, 40, 50]));
        let b_ints = Value::new_object(gc, Reference::from(vec![99i32, 20, 30, 41, 50]));
        let int_diff = vectorized_mismatch(
            thread,
            Parameters::new(vec![
                a_ints,
                Value::Long(4),
                b_ints,
                Value::Long(4),
                Value::Int(4),
                Value::Int(2),
            ]),
        )?;
        assert_eq!(int_diff, Some(Value::Int(2)));
        Ok(())
    }

    #[tokio::test]
    async fn test_java_arrays_mismatch_and_equals() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let a = Value::new_object(gc, Reference::from(vec![1i8, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        let b = Value::new_object(gc, Reference::from(vec![1i8, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        let eq = thread
            .invoke("java.util.Arrays", "equals([B[B)Z", &[a.clone(), b])
            .await?;
        assert_eq!(eq, Some(Value::Int(1)));

        let c = Value::new_object(gc, Reference::from(vec![1i8, 2, 3, 4, 5, 6, 7, 99, 9, 10]));
        let mm = thread
            .invoke("java.util.Arrays", "mismatch([B[B)I", &[a, c])
            .await?;
        assert_eq!(mm, Some(Value::Int(7)));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_vectorized_mismatch_foreign_and_bounds_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        vm.native_memory().set_allow_foreign_host_access(true);

        let mut buf_a = Box::new([0u8; 32]);
        let mut buf_b = Box::new([0u8; 32]);
        for (i, slot) in buf_a.iter_mut().enumerate() {
            *slot = u8::try_from(i + 1).expect("byte");
        }
        buf_b.copy_from_slice(&*buf_a);
        let addr_a = i64::try_from(buf_a.as_mut_ptr().expose_provenance()).expect("host addr");
        let addr_b = i64::try_from(buf_b.as_mut_ptr().expose_provenance()).expect("host addr");

        // Equal foreign host buffers -> -1.
        let eq = vectorized_mismatch(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr_a),
                Value::Object(None),
                Value::Long(addr_b),
                Value::Int(32),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(eq, Some(Value::Int(-1)));

        // Mutate foreign buffer B at index 17 -> must detect mismatch at 17 (not -1).
        if let Some(slot) = buf_b.get_mut(17) {
            *slot ^= 0xFF;
        }
        let diff = vectorized_mismatch(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr_a),
                Value::Object(None),
                Value::Long(addr_b),
                Value::Int(32),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(diff, Some(Value::Int(17)));

        // Mixed heap zero byte[] vs non-zero foreign host buffer -> must detect mismatch at 0.
        let zeros = Value::new_object(gc, Reference::from(vec![0i8; 32]));
        let mixed = vectorized_mismatch(
            thread.clone(),
            Parameters::new(vec![
                zeros.clone(),
                Value::Long(0),
                Value::Object(None),
                Value::Long(addr_a),
                Value::Int(32),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(mixed, Some(Value::Int(0)));

        // Out-of-bounds heap read must return Err rather than silently returning -1.
        let oob = vectorized_mismatch(
            thread.clone(),
            Parameters::new(vec![
                zeros.clone(),
                Value::Long(24),
                zeros,
                Value::Long(0),
                Value::Int(16),
                Value::Int(0),
            ]),
        );
        assert!(oob.is_err());

        // Unauthorized foreign host access must return Err rather than silently returning -1.
        vm.native_memory().set_allow_foreign_host_access(false);
        let denied = vectorized_mismatch(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(addr_a),
                Value::Object(None),
                Value::Long(addr_b),
                Value::Int(32),
                Value::Int(0),
            ]),
        );
        assert!(denied.is_err());
        Ok(())
    }
}
