use ristretto_types::native_memory::NativeMemory;
use ristretto_types::{Error::InternalError, Result};

/// Parses an array of `IOVec` entries from native memory.
/// Each entry matches the native `iovec` layout: a pointer-sized base address
/// followed by a pointer-sized length (e.g. 16 bytes on 64-bit, 8 bytes on 32-bit).
pub(super) fn parse_iovecs(
    memory: &NativeMemory,
    address: i64,
    count: i32,
) -> Result<Vec<(i64, usize)>> {
    let count =
        usize::try_from(count).map_err(|_| InternalError("negative iovec count".to_string()))?;
    let ptr_size = size_of::<usize>();
    let entry_size = ptr_size * 2;
    let entry_size_i64 = i64::try_from(entry_size).map_err(|e| InternalError(e.to_string()))?;
    let ptr_size_i64 = i64::try_from(ptr_size).map_err(|e| InternalError(e.to_string()))?;
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count)
        .map_err(|error| InternalError(format!("iovec allocation failed: {error}")))?;
    for i in 0..count {
        let offset = i64::try_from(i)
            .ok()
            .and_then(|index| index.checked_mul(entry_size_i64))
            .ok_or_else(|| InternalError("iovec address overflow".to_string()))?;
        let entry_addr = address
            .checked_add(offset)
            .ok_or_else(|| InternalError("iovec address overflow".to_string()))?;
        let length_addr = entry_addr
            .checked_add(ptr_size_i64)
            .ok_or_else(|| InternalError("iovec address overflow".to_string()))?;
        let base_bytes = crate::foreign_memory::try_read_bytes(memory, entry_addr, ptr_size)
            .ok_or_else(|| InternalError("invalid iovec base address".to_string()))?;
        let len_bytes = crate::foreign_memory::try_read_bytes(memory, length_addr, ptr_size)
            .ok_or_else(|| InternalError("invalid iovec length address".to_string()))?;
        let base = match ptr_size {
            8 => i64::from_ne_bytes(
                base_bytes
                    .try_into()
                    .map_err(|_| InternalError("iov base".into()))?,
            ),
            4 => i64::from(u32::from_ne_bytes(
                base_bytes
                    .try_into()
                    .map_err(|_| InternalError("iov base".into()))?,
            )),
            _ => {
                return Err(InternalError(format!(
                    "unsupported pointer size: {ptr_size}"
                )));
            }
        };
        let len_usize = match ptr_size {
            8 => {
                let len = i64::from_ne_bytes(
                    len_bytes
                        .try_into()
                        .map_err(|_| InternalError("iov len".into()))?,
                );
                usize::try_from(len).map_err(|e| InternalError(e.to_string()))?
            }
            4 => u32::from_ne_bytes(
                len_bytes
                    .try_into()
                    .map_err(|_| InternalError("iov len".into()))?,
            ) as usize,
            _ => {
                return Err(InternalError(format!(
                    "unsupported pointer size: {ptr_size}"
                )));
            }
        };
        entries.push((base, len_usize));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_vectors_use_the_java_address_size_for_each_base_and_length() -> Result<()> {
        let memory = NativeMemory::new();
        let data = memory.allocate(8).expect("data buffer");
        let first = usize::try_from(data)?;
        let mut bytes = Vec::new();
        for word in [first, 3, 0, 0, first + 3, 5] {
            bytes.extend_from_slice(&word.to_ne_bytes());
        }
        let vectors = memory.allocate(bytes.len()).expect("vector table");
        memory.write_bytes(vectors, &bytes);
        assert_eq!(
            parse_iovecs(&memory, vectors, 3)?,
            vec![(data, 3), (0, 0), (data + 3, 5)]
        );
        // Error paths: negative count, invalid base address, negative length, address overflow
        assert!(parse_iovecs(&memory, vectors, -1).is_err());
        assert!(parse_iovecs(&memory, 0, 1).is_err());
        assert!(parse_iovecs(&memory, i64::MAX - 4, 2).is_err());
        #[cfg(target_pointer_width = "64")]
        {
            let neg_vec = memory.allocate(16).expect("neg_vec");
            let mut bad = Vec::new();
            bad.extend_from_slice(&0i64.to_ne_bytes());
            bad.extend_from_slice(&(-5i64).to_ne_bytes());
            memory.write_bytes(neg_vec, &bad);
            assert!(parse_iovecs(&memory, neg_vec, 1).is_err());
            memory.free(neg_vec);
        }
        memory.free(vectors);
        memory.free(data);
        Ok(())
    }
}
