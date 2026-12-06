use crate::bounds;
use crate::foreign_memory;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{GreaterThan, GreaterThanOrEqual};
use ristretto_classloader::{GcObject, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, OutOfMemoryError};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.allocateMemory0(J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn allocate_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = parameters.pop_long()?;
    if bytes < 0 {
        return Err(
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Invalid memory allocation size: {bytes}"
            ))
            .into(),
        );
    }
    if bytes == 0 {
        return Ok(Some(Value::Long(0)));
    }
    let size = usize::try_from(bytes)
        .map_err(|_| OutOfMemoryError(format!("Unable to allocate {bytes} bytes")))?;
    let vm = thread.vm()?;
    let address = vm
        .native_memory()
        .allocate(size)
        .ok_or_else(|| OutOfMemoryError(format!("Unable to allocate {bytes} bytes")))?;
    Ok(Some(Value::Long(address)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.copyMemory0(Ljava/lang/Object;JLjava/lang/Object;JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn copy_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = usize::try_from(parameters.pop_long()?)?;
    let destination_offset = parameters.pop_long()?;
    let mut destination = parameters.pop()?;
    let source_offset = parameters.pop_long()?;
    let source = parameters.pop()?;

    if bytes == 0 {
        return Ok(None);
    }

    let src_is_null = source.is_null();
    let dst_is_null = destination.is_null();

    let vm = thread.vm()?;
    let native_mem = vm.native_memory();

    match (src_is_null, dst_is_null) {
        (true, true) => {
            // native-to-native
            let data = foreign_memory::read_bytes(native_mem, source_offset, bytes)?;
            foreign_memory::write_bytes(native_mem, destination_offset, &data)?;
        }
        (false, true) => {
            // array-to-native
            let Value::Object(Some(src_ref)) = &source else {
                return Ok(None);
            };
            let guard = src_ref.as_reference()?;
            if let Some(src_bytes) = guard.as_bytes() {
                let src_off = usize::try_from(source_offset)?;
                let copy_len = bytes.min(src_bytes.len().saturating_sub(src_off));
                if copy_len > 0 {
                    let source_bytes =
                        bounds::range(src_bytes, src_off..src_off + copy_len, "copyMemory0")?;
                    foreign_memory::write_bytes(native_mem, destination_offset, source_bytes)?;
                }
            }
        }
        (true, false) => {
            // native-to-array
            let Value::Object(Some(dst_ref)) = &destination else {
                return Ok(None);
            };
            let data = foreign_memory::read_bytes(native_mem, source_offset, bytes)?;
            let mut guard = dst_ref.as_reference_mut()?;
            if let Some(dst_bytes) = guard.as_bytes_mut() {
                let dst_off = usize::try_from(destination_offset)?;
                let copy_len = bytes.min(dst_bytes.len().saturating_sub(dst_off));
                if copy_len > 0 {
                    let destination_bytes =
                        bounds::range_mut(dst_bytes, dst_off..dst_off + copy_len, "copyMemory0")?;
                    let source_bytes = bounds::range_to(&data, ..copy_len, "copyMemory0")?;
                    destination_bytes.copy_from_slice(source_bytes);
                }
            }
        }
        (false, false) => {
            // array-to-array
            let (Value::Object(Some(dst_ref)), Value::Object(Some(src_ref))) =
                (&mut destination, &source)
            else {
                return Ok(None);
            };

            let data = {
                let guard = src_ref.as_reference()?;
                let Some(src_bytes) = guard.as_bytes() else {
                    return Ok(None);
                };
                let src_off = usize::try_from(source_offset)?;
                let copy_len = bytes.min(src_bytes.len().saturating_sub(src_off));
                let source_bytes =
                    bounds::range(src_bytes, src_off..src_off + copy_len, "copyMemory0")?;
                source_bytes.to_vec()
            };

            if data.is_empty() {
                return Ok(None);
            }

            let mut guard = dst_ref.as_reference_mut()?;
            if let Some(dst_bytes) = guard.as_bytes_mut() {
                let dst_off = usize::try_from(destination_offset)?;
                let copy_len = data.len().min(dst_bytes.len().saturating_sub(dst_off));
                if copy_len > 0 {
                    let destination_bytes =
                        bounds::range_mut(dst_bytes, dst_off..dst_off + copy_len, "copyMemory0")?;
                    let source_bytes = bounds::range_to(&data, ..copy_len, "copyMemory0")?;
                    destination_bytes.copy_from_slice(source_bytes);
                }
            }
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.copySwapMemory0(Ljava/lang/Object;JLjava/lang/Object;JJJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn copy_swap_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let element_size = parameters.pop_long()?;
    let bytes = parameters.pop_long()?;
    let dest_offset_raw = parameters.pop_long()?;
    let dest = parameters.pop()?;
    let src_offset_raw = parameters.pop_long()?;
    let src = parameters.pop()?;

    let element_size = usize::try_from(element_size)?;
    let bytes = usize::try_from(bytes)?;

    // Validate element size (must be 2, 4, or 8)
    if element_size != 2 && element_size != 4 && element_size != 8 {
        return Err(
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Invalid element size: {element_size}"
            ))
            .into(),
        );
    }

    if bytes == 0 {
        return Ok(None);
    }

    let vm = thread.vm()?;
    let native_mem = vm.native_memory();

    // Read source bytes (supporting both null-base native memory and heap primitive arrays)
    let src_slice_owned: Vec<u8> = if src.is_null() {
        foreign_memory::read_bytes(native_mem, src_offset_raw, bytes)?
    } else {
        let src_offset = usize::try_from(src_offset_raw)?;
        let src_ref = src.as_reference()?;
        let Some(src_bytes) = src_ref.as_bytes() else {
            return Err(InternalError(
                "copySwapMemory0: Invalid source type".to_string(),
            ));
        };
        let Some(src_end) = src_offset.checked_add(bytes) else {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(src_offset)?,
                length: src_bytes.len(),
            }
            .into());
        };
        if src_end > src_bytes.len() {
            return Err(ArrayIndexOutOfBoundsException {
                index: i32::try_from(src_end)?,
                length: src_bytes.len(),
            }
            .into());
        }
        bounds::range(src_bytes, src_offset..src_end, "copySwapMemory0")?.to_vec()
    };

    // Swap bytes according to element size
    let mut swapped = Vec::with_capacity(bytes);
    for chunk in src_slice_owned.chunks(element_size) {
        swapped.extend(chunk.iter().rev());
    }

    // Write to destination (supporting both null-base native memory and heap primitive arrays)
    if dest.is_null() {
        foreign_memory::write_bytes(native_mem, dest_offset_raw, &swapped)?;
        return Ok(None);
    }

    let dest_offset = usize::try_from(dest_offset_raw)?;
    let mut dest_ref = dest.as_reference_mut()?;
    let Some(dest_slice) = dest_ref.as_bytes_mut() else {
        return Err(InternalError(
            "copySwapMemory0: Invalid destination type".to_string(),
        ));
    };

    let Some(dest_end) = dest_offset.checked_add(bytes) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(dest_offset)?,
            length: dest_slice.len(),
        }
        .into());
    };
    if dest_end > dest_slice.len() {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(dest_end)?,
            length: dest_slice.len(),
        }
        .into());
    }
    let dest_slice = bounds::range_mut(dest_slice, dest_offset..dest_end, "copySwapMemory0")?;
    dest_slice.copy_from_slice(&swapped);

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.freeMemory0(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn free_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    if address != 0 {
        let vm = thread.vm()?;
        vm.native_memory().free(address);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getUncompressedObject(J)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_uncompressed_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    if address == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let candidate = if vm.native_memory().contains(address) {
        vm.native_memory()
            .read_i64(address)
            .and_then(|raw_oop| usize::try_from(raw_oop.cast_unsigned()).ok())
    } else {
        usize::try_from(address.cast_unsigned()).ok()
    };
    let object = candidate.and_then(|addr| GcObject::try_from_raw_address(gc, addr));
    Ok(Some(Value::Object(object)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.reallocateMemory0(JJ)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn reallocate_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes = parameters.pop_long()?;
    let address = parameters.pop_long()?;

    if bytes < 0 {
        return Err(
            ristretto_types::JavaError::IllegalArgumentException(format!(
                "Invalid memory reallocation size: {bytes}"
            ))
            .into(),
        );
    }

    let size = usize::try_from(bytes)
        .map_err(|_| OutOfMemoryError(format!("Unable to reallocate {bytes} bytes")))?;
    let vm = thread.vm()?;
    let new_address = vm
        .native_memory()
        .reallocate(address, size)
        .ok_or_else(|| OutOfMemoryError(format!("Unable to reallocate {bytes} bytes")))?;
    Ok(Some(Value::Long(new_address)))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.setMemory0(Ljava/lang/Object;JJB)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_memory_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let value = parameters.pop_int()? as u8;
    let bytes = parameters.pop_long()?;
    let offset = parameters.pop_long()?;
    let object = parameters.pop()?;

    let bytes = usize::try_from(bytes)?;
    if bytes == 0 {
        return Ok(None);
    }

    if object.is_null() {
        // Null base means native memory
        let vm = thread.vm()?;
        foreign_memory::set_bytes(vm.native_memory(), offset, bytes, value)?;
        return Ok(None);
    }

    let offset = usize::try_from(offset)?;

    let mut reference = object.as_reference_mut()?;
    let Some(slice) = reference.as_bytes_mut() else {
        return Err(InternalError("setMemory0: Invalid object type".to_string()));
    };

    let Some(end) = offset.checked_add(bytes) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(offset)?,
            length: slice.len(),
        }
        .into());
    };
    if end > slice.len() {
        return Err(ArrayIndexOutOfBoundsException {
            index: i32::try_from(end)?,
            length: slice.len(),
        }
        .into());
    }

    let slice = bounds::range_mut(slice, offset..end, "setMemory0")?;
    slice.fill(value);

    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.writeback0(J)V", GreaterThan(JAVA_11))]
pub fn writeback_0<T: Thread + 'static>(
    #[cfg_attr(
        not(all(target_arch = "x86_64", not(target_family = "wasm"))),
        expect(unused_variables)
    )]
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;

    #[cfg(all(target_arch = "x86_64", not(target_family = "wasm")))]
    {
        if address > 0 {
            let vm = thread.vm()?;
            vm.native_memory().with_host_range(address, 1, |ptr, _| {
                #[expect(unsafe_code)]
                // SAFETY: `ptr` points to a valid byte inside a pinned live allocation whose read
                // lock is held for the duration of `_mm_clflush`.
                unsafe {
                    std::arch::x86_64::_mm_clflush(ptr);
                }
            });
        }
    }

    #[cfg(not(all(target_arch = "x86_64", not(target_family = "wasm"))))]
    {
        let _ = address;
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }

    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.writebackPostSync0()V", GreaterThan(JAVA_11))]
pub fn writeback_post_sync_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.writebackPreSync0()V", GreaterThan(JAVA_11))]
pub fn writeback_pre_sync_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok(None)
}
