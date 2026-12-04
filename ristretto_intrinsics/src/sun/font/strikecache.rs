use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

/// Size of a native pointer in bytes.
const NATIVE_ADDRESS_SIZE: usize = size_of::<usize>();

/// Layout offsets matching `OpenJDK`'s `GlyphInfo` / `StrikeCache.GlyphImageLayout`.
const X_ADVANCE_OFFSET: i64 = 0;
const Y_ADVANCE_OFFSET: i64 = 4;
const WIDTH_OFFSET: i64 = 8;
const HEIGHT_OFFSET: i64 = 10;
const ROW_BYTES_OFFSET: i64 = 12;
const MANAGED_OFFSET: i64 = 14;
const TOP_LEFT_X_OFFSET: i64 = 16;
const TOP_LEFT_Y_OFFSET: i64 = 20;
const CACHE_CELL_OFFSET: i64 = 24;

#[derive(Debug)]
struct InvisibleGlyphPointer(i64);

fn glyph_info_size() -> usize {
    24 + 2 * NATIVE_ADDRESS_SIZE
}

fn pixel_data_offset() -> i64 {
    i64::try_from(24 + NATIVE_ADDRESS_SIZE).unwrap_or(32)
}

fn invisible_glyph_pointer<V: VM + ?Sized>(vm: &V) -> Result<i64> {
    let size = glyph_info_size();
    let ptr = vm.resource_manager().get_or_init(|| {
        let addr = vm.native_memory().allocate(size).unwrap_or(0);
        if addr != 0 {
            vm.native_memory().write_bytes(addr, &vec![0u8; size]);
        }
        InvisibleGlyphPointer(addr)
    })?;
    if ptr.0 == 0 {
        return Err(InternalError(
            "failed to allocate StrikeCache invisible glyph buffer".to_string(),
        ));
    }
    Ok(ptr.0)
}

#[intrinsic_method("sun/font/StrikeCache.freeIntMemory([IJ)V", Any)]
pub fn free_int_memory<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_context = parameters.pop_long()?;
    let glyph_ptrs = parameters.pop()?;
    if glyph_ptrs.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let invisible = invisible_glyph_pointer(vm.as_ref()).unwrap_or(0);
    let ptrs = glyph_ptrs.as_int_vec_ref()?;
    for &ptr in ptrs.iter() {
        let addr = i64::from(ptr);
        if addr != 0 && addr != invisible {
            vm.native_memory().free(addr);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/font/StrikeCache.freeIntPointer(I)V", Any)]
pub fn free_int_pointer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = i64::from(parameters.pop_int()?);
    if ptr != 0 {
        let vm = thread.vm()?;
        let invisible = invisible_glyph_pointer(vm.as_ref()).unwrap_or(0);
        if ptr != invisible {
            vm.native_memory().free(ptr);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/font/StrikeCache.freeLongMemory([JJ)V", Any)]
pub fn free_long_memory<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_context = parameters.pop_long()?;
    let glyph_ptrs = parameters.pop()?;
    if glyph_ptrs.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let invisible = invisible_glyph_pointer(vm.as_ref()).unwrap_or(0);
    let ptrs = glyph_ptrs.as_long_vec_ref()?;
    for &addr in ptrs.iter() {
        if addr != 0 && addr != invisible {
            vm.native_memory().free(addr);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/font/StrikeCache.freeLongPointer(J)V", Any)]
pub fn free_long_pointer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    if ptr != 0 {
        let vm = thread.vm()?;
        let invisible = invisible_glyph_pointer(vm.as_ref()).unwrap_or(0);
        if ptr != invisible {
            vm.native_memory().free(ptr);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/font/StrikeCache.getGlyphCacheDescription([J)V",
    LessThanOrEqual(JAVA_21)
)]
pub fn get_glyph_cache_description<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let info_array = parameters.pop()?;
    if info_array.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let invisible_ptr = invisible_glyph_pointer(vm.as_ref())?;
    let values = [
        i64::try_from(NATIVE_ADDRESS_SIZE).unwrap_or(8),
        i64::try_from(glyph_info_size()).unwrap_or(40),
        X_ADVANCE_OFFSET,
        Y_ADVANCE_OFFSET,
        WIDTH_OFFSET,
        HEIGHT_OFFSET,
        ROW_BYTES_OFFSET,
        TOP_LEFT_X_OFFSET,
        TOP_LEFT_Y_OFFSET,
        pixel_data_offset(),
        invisible_ptr,
        CACHE_CELL_OFFSET,
        MANAGED_OFFSET,
    ];
    let mut elements = info_array.as_long_vec_mut()?;
    for (slot, value) in elements.iter_mut().zip(values) {
        *slot = value;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/font/StrikeCache.getInvisibleGlyphPtr()J",
    GreaterThanOrEqual(JAVA_25)
)]
pub fn get_invisible_glyph_ptr<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let ptr = invisible_glyph_pointer(vm.as_ref())?;
    Ok(Some(Value::Long(ptr)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_free_int_memory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_int_memory(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_int_pointer() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_int_pointer(thread, Parameters::new(vec![Value::Int(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_long_memory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_long_memory(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_long_pointer() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = free_long_pointer(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_glyph_cache_description() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let array = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i64; 13]));
        let result = get_glyph_cache_description(thread, Parameters::new(vec![array.clone()]))?;
        assert_eq!(result, None);
        let elements = array.as_long_vec_ref()?;
        assert_eq!(
            elements.first().copied(),
            Some(i64::try_from(NATIVE_ADDRESS_SIZE).unwrap_or(8))
        );
        assert_ne!(elements.get(10).copied(), Some(0));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_invisible_glyph_ptr() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_invisible_glyph_ptr(thread, Parameters::default())?;
        let Some(Value::Long(ptr)) = result else {
            return Err(InternalError("expected long pointer".to_string()));
        };
        assert_ne!(ptr, 0);
        Ok(())
    }
}
