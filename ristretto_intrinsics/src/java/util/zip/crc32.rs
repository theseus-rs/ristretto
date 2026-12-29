use crate::bounds;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;
use std::sync::LazyLock;

/// CRC-32 lookup table using the IEEE 802.3 polynomial
static CRC32_TABLE: LazyLock<[u32; 256]> = LazyLock::new(|| {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        #[expect(clippy::cast_possible_truncation)]
        let mut crc = i as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
        *entry = crc;
    }
    table
});

/// Update CRC-32 checksum with a single byte.
#[intrinsic_method("java/util/zip/CRC32.update(II)I", Any)]
pub fn update<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let b = parameters.pop_int()? as u8;
    #[expect(clippy::cast_sign_loss)]
    let crc = parameters.pop_int()? as u32;

    // CRC-32 is computed with inverted bits
    let crc = crc ^ 0xffff_ffff;
    #[expect(clippy::cast_possible_truncation)]
    let index = ((crc as u8) ^ b) as usize;
    let table_value = CRC32_TABLE.get(index).copied().unwrap_or_default();
    let crc = table_value ^ (crc >> 8);
    let result = crc ^ 0xffff_ffff;

    #[expect(clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(result as i32)))
}

#[intrinsic_method("java/util/zip/CRC32.updateByteBuffer(IJII)I", LessThanOrEqual(JAVA_8))]
pub fn update_byte_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    update_byte_buffer_0(thread, parameters)
}

fn update_crc32_slice(crc: u32, data: &[u8]) -> u32 {
    let mut crc = crc ^ 0xffff_ffff;
    for &byte in data {
        #[expect(clippy::cast_possible_truncation)]
        let index = ((crc as u8) ^ byte) as usize;
        let table_value = CRC32_TABLE.get(index).copied().unwrap_or_default();
        crc = table_value ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// Update CRC-32 checksum from a direct byte buffer.
#[intrinsic_method("java/util/zip/CRC32.updateByteBuffer0(IJII)I", GreaterThan(JAVA_8))]
pub fn update_byte_buffer_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let addr = parameters.pop_long()?;
    #[expect(clippy::cast_sign_loss)]
    let crc = parameters.pop_int()? as u32;

    if len <= 0 {
        #[expect(clippy::cast_possible_wrap)]
        return Ok(Some(Value::Int(crc as i32)));
    }

    let vm = thread.vm()?;
    let len = usize::try_from(len)?;
    let start = addr.wrapping_add(i64::from(off));
    let data = crate::foreign_memory::read_bytes(vm.native_memory(), start, len)?;
    let result = update_crc32_slice(crc, &data);

    #[expect(clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(result as i32)))
}

#[intrinsic_method("java/util/zip/CRC32.updateBytes(I[BII)I", LessThanOrEqual(JAVA_8))]
pub fn update_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    update_bytes_0(thread, parameters)
}

/// Update CRC-32 checksum from a byte array.
#[intrinsic_method("java/util/zip/CRC32.updateBytes0(I[BII)I", GreaterThan(JAVA_8))]
pub fn update_bytes_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let array_ref = parameters.pop_reference()?;
    #[expect(clippy::cast_sign_loss)]
    let crc = parameters.pop_int()? as u32;

    let Some(array_ref) = array_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "byte array is null".to_string(),
        ))
        .into());
    };

    if len <= 0 {
        #[expect(clippy::cast_possible_wrap)]
        return Ok(Some(Value::Int(crc as i32)));
    }

    #[expect(clippy::cast_sign_loss)]
    let off = off as usize;
    #[expect(clippy::cast_sign_loss)]
    let len = len as usize;

    let guard = array_ref.as_reference()?;
    let bytes = guard.as_byte_vec_ref()?;

    let Some(end) = off.checked_add(len) else {
        return Err(ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
            index: i32::MAX,
            length: bytes.len(),
        }
        .into());
    };
    if off >= bytes.len() || end > bytes.len() {
        return Err(ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
            #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
            index: end as i32,
            length: bytes.len(),
        }
        .into());
    }

    let mut crc = crc ^ 0xffff_ffff;

    for &b in bounds::range(bytes, off..end, "CRC32.updateBytes")? {
        #[expect(clippy::cast_sign_loss)]
        let byte = b as u8;
        #[expect(clippy::cast_possible_truncation)]
        let index = ((crc as u8) ^ byte) as usize;
        let table_value = CRC32_TABLE.get(index).copied().unwrap_or_default();
        crc = table_value ^ (crc >> 8);
    }

    let result = crc ^ 0xffff_ffff;
    #[expect(clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(result as i32)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_update() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Test with initial crc = 0
        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_int(i32::from(b'a')); // byte 'a'

        let result = update(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;

        // Known CRC32 value for single byte 'a' starting from 0
        assert_eq!(crc, 0xe8b7_be43u32.cast_signed());
        Ok(())
    }

    #[tokio::test]
    async fn test_update_sequence() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Update with 'a', 'b', 'c'
        let mut crc = 0i32;

        for byte in *b"abc" {
            let mut parameters = Parameters::default();
            parameters.push_int(crc);
            parameters.push_int(i32::from(byte));
            let result = update(thread.clone(), parameters)?;
            crc = result.expect("crc value").as_i32()?;
        }

        // Known CRC32 for "abc"
        assert_eq!(crc, 0x3524_41c2u32.cast_signed());
        Ok(())
    }

    #[tokio::test]
    async fn test_update_bytes_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let bytes: Vec<i8> = vec![b'a'.cast_signed(), b'b'.cast_signed(), b'c'.cast_signed()];
        let reference = Reference::from(bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let value = Value::new_object(gc, reference);
        let Value::Object(wrapped_object) = value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_reference(wrapped_object);
        parameters.push_int(0); // offset
        parameters.push_int(3); // length

        let result = update_bytes_0(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;

        // Same as updating byte by byte
        assert_eq!(crc, 0x3524_41c2u32.cast_signed());
        Ok(())
    }

    #[tokio::test]
    async fn test_update_bytes() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;

        let bytes: Vec<i8> = vec![b'a'.cast_signed(), b'b'.cast_signed(), b'c'.cast_signed()];
        let reference = Reference::from(bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let value = Value::new_object(gc, reference);
        let Value::Object(wrapped_object) = value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_reference(wrapped_object);
        parameters.push_int(0); // offset
        parameters.push_int(3); // length

        let result = update_bytes(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;

        assert_eq!(crc, 0x3524_41c2u32.cast_signed());
        Ok(())
    }

    #[tokio::test]
    async fn test_update_bytes_with_offset() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;

        let bytes: Vec<i8> = vec![
            b'x'.cast_signed(),
            b'a'.cast_signed(),
            b'b'.cast_signed(),
            b'c'.cast_signed(),
            b'y'.cast_signed(),
        ];
        let reference = Reference::from(bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let value = Value::new_object(gc, reference);
        let Value::Object(wrapped_object) = value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_reference(wrapped_object);
        parameters.push_int(1); // offset; skip 'x'
        parameters.push_int(3); // length; just 'a', 'b', 'c'

        let result = update_bytes_0(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;

        // Same as "abc"
        assert_eq!(crc, 0x3524_41c2u32.cast_signed());
        Ok(())
    }

    #[tokio::test]
    async fn test_update_bytes_null_array() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");

        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_reference(None); // null array
        parameters.push_int(0); // offset
        parameters.push_int(3); // length

        let result = update_bytes_0(thread, parameters);
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_update_bytes_zero_length() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;

        let bytes: Vec<i8> = vec![b'a'.cast_signed(), b'b'.cast_signed(), b'c'.cast_signed()];
        let reference = Reference::from(bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let value = Value::new_object(gc, reference);
        let Value::Object(wrapped_object) = value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_reference(wrapped_object);
        parameters.push_int(0); // offset
        parameters.push_int(0); // length = 0

        let result = update_bytes_0(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;

        // CRC unchanged with zero length
        assert_eq!(crc, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_update_byte_buffer() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;

        // Test with zero length; should return unchanged crc
        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_long(0); // addr (dummy)
        parameters.push_int(0); // offset
        parameters.push_int(0); // length = 0

        let result = update_byte_buffer(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;

        // CRC unchanged with zero length
        assert_eq!(crc, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_update_byte_buffer_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // Test with zero length; should return unchanged crc
        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_long(0); // addr (dummy)
        parameters.push_int(0); // offset
        parameters.push_int(0); // length = 0

        let result = update_byte_buffer_0(thread.clone(), parameters)?;
        let crc = result.expect("crc value").as_i32()?;
        assert_eq!(crc, 0);

        // Test with native memory data at non-zero offset
        let payload = b"xx123456789yy";
        let addr = vm
            .native_memory()
            .allocate(payload.len())
            .expect("allocate native memory");
        vm.native_memory().write_bytes(addr, payload);
        let mut parameters = Parameters::default();
        parameters.push_int(0); // crc
        parameters.push_long(addr);
        parameters.push_int(2); // offset
        parameters.push_int(9); // "123456789"
        let result = update_byte_buffer_0(thread, parameters)?;
        let crc = result.expect("crc value").as_i32()?;
        // Standard IEEE CRC-32 of "123456789" is 0xcbf43926
        assert_eq!(crc, 0xcbf4_3926u32.cast_signed());
        vm.native_memory().free(addr);
        Ok(())
    }
}
