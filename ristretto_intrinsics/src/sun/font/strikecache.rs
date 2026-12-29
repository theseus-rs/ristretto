use crate::sun::font::engine::FontEngine;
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

/// Decoded `GlyphInfo` record read from VM native memory.
#[derive(Clone, Debug)]
pub(crate) struct GlyphInfoData {
    pub advance_x: f32,
    pub advance_y: f32,
    pub width: u16,
    pub height: u16,
    pub row_bytes: u16,
    pub top_left_x: f32,
    pub top_left_y: f32,
    pub image_ptr: i64,
}

#[must_use]
pub(crate) fn glyph_info_size() -> usize {
    24 + 2 * NATIVE_ADDRESS_SIZE
}

#[must_use]
fn pixel_data_offset() -> i64 {
    i64::try_from(24 + NATIVE_ADDRESS_SIZE).unwrap_or(32)
}

/// Returns the per-VM shared zeroed invisible glyph `GlyphInfo*` pointer.
///
/// # Errors
///
/// Returns an error if native memory allocation fails.
pub(crate) fn invisible_glyph_pointer<V: VM + ?Sized>(vm: &V) -> Result<i64> {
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

/// Allocates a single contiguous `GlyphInfo + pixels` block in VM native memory and returns its
/// address.
///
/// Storing pixel bytes immediately after the `GlyphInfo` header guarantees that a single
/// `StrikeCache.freeLongPointer` / `freeIntPointer` call frees both header and image bytes cleanly
/// with zero leaks.
///
/// # Errors
///
/// Returns an error if native memory allocation fails.
#[expect(clippy::too_many_arguments)]
pub(crate) fn write_glyph_info<V: VM + ?Sized>(
    vm: &V,
    advance_x: f32,
    advance_y: f32,
    width: u16,
    height: u16,
    row_bytes: u16,
    top_left_x: f32,
    top_left_y: f32,
    pixels: &[u8],
) -> Result<i64> {
    let header_size = glyph_info_size();
    let total_size = header_size
        .checked_add(pixels.len())
        .ok_or_else(|| InternalError("glyph info allocation size overflow".to_string()))?;
    let addr = vm
        .native_memory()
        .allocate(total_size)
        .ok_or_else(|| InternalError("failed to allocate GlyphInfo native memory".to_string()))?;

    let mut buffer = vec![0u8; total_size];
    let write_at = |buf: &mut [u8], offset: usize, src: &[u8]| {
        if let Some(end) = offset.checked_add(src.len())
            && let Some(dst) = buf.get_mut(offset..end)
        {
            dst.copy_from_slice(src);
        }
    };
    write_at(&mut buffer, 0, &advance_x.to_ne_bytes());
    write_at(&mut buffer, 4, &advance_y.to_ne_bytes());
    write_at(&mut buffer, 8, &width.to_ne_bytes());
    write_at(&mut buffer, 10, &height.to_ne_bytes());
    write_at(&mut buffer, 12, &row_bytes.to_ne_bytes());
    // managed = 0, padding = 0
    write_at(&mut buffer, 16, &top_left_x.to_ne_bytes());
    write_at(&mut buffer, 20, &top_left_y.to_ne_bytes());
    // cellInfo = 0 at offset 24..24 + NATIVE_ADDRESS_SIZE

    let image_ptr = if width == 0 || height == 0 || pixels.is_empty() {
        0usize
    } else {
        usize::try_from(addr)
            .ok()
            .and_then(|base| base.checked_add(header_size))
            .unwrap_or(0)
    };
    write_at(
        &mut buffer,
        24 + NATIVE_ADDRESS_SIZE,
        &image_ptr.to_ne_bytes(),
    );
    if !pixels.is_empty() {
        write_at(&mut buffer, header_size, pixels);
    }

    vm.native_memory().write_bytes(addr, &buffer);
    Ok(addr)
}

/// Reads a `GlyphInfo` struct from VM native memory without heap allocation.
#[must_use]
pub(crate) fn read_glyph_info<V: VM + ?Sized>(vm: &V, addr: i64) -> Option<GlyphInfoData> {
    if addr == 0 {
        return None;
    }
    let header_size = glyph_info_size();
    let mut stack = [0u8; 24 + 2 * size_of::<usize>()];
    let bytes = stack.get_mut(..header_size)?;
    vm.native_memory().try_read_into(addr, bytes)?;
    let advance_x = f32::from_ne_bytes(bytes.get(0..4)?.try_into().ok()?);
    let advance_y = f32::from_ne_bytes(bytes.get(4..8)?.try_into().ok()?);
    let width = u16::from_ne_bytes(bytes.get(8..10)?.try_into().ok()?);
    let height = u16::from_ne_bytes(bytes.get(10..12)?.try_into().ok()?);
    let row_bytes = u16::from_ne_bytes(bytes.get(12..14)?.try_into().ok()?);
    let top_left_x = f32::from_ne_bytes(bytes.get(16..20)?.try_into().ok()?);
    let top_left_y = f32::from_ne_bytes(bytes.get(20..24)?.try_into().ok()?);
    let img_offset = 24 + NATIVE_ADDRESS_SIZE;
    let img_end = img_offset + NATIVE_ADDRESS_SIZE;
    let image_addr = usize::from_ne_bytes(bytes.get(img_offset..img_end)?.try_into().ok()?);
    let image_ptr = i64::try_from(image_addr).unwrap_or(0);
    Some(GlyphInfoData {
        advance_x,
        advance_y,
        width,
        height,
        row_bytes,
        top_left_x,
        top_left_y,
        image_ptr,
    })
}

/// Reads the raw pixel buffer referenced by a `GlyphInfoData` record.
#[must_use]
pub(crate) fn read_glyph_pixels<V: VM + ?Sized>(vm: &V, info: &GlyphInfoData) -> Option<Vec<u8>> {
    if info.image_ptr == 0 || info.width == 0 || info.height == 0 || info.row_bytes == 0 {
        return None;
    }
    let len = usize::from(info.row_bytes).checked_mul(usize::from(info.height))?;
    vm.native_memory().try_read_bytes(info.image_ptr, len)
}

/// Reads the raw pixel buffer referenced by a `GlyphInfoData` record into `buf` (reusing its
/// allocation across glyphs in a `GlyphList`). Returns `true` if pixel bytes were populated.
pub(crate) fn read_glyph_pixels_into<V: VM + ?Sized>(
    vm: &V,
    info: &GlyphInfoData,
    buf: &mut Vec<u8>,
) -> bool {
    buf.clear();
    if info.image_ptr == 0 || info.width == 0 || info.height == 0 || info.row_bytes == 0 {
        return false;
    }
    let Some(len) = usize::from(info.row_bytes).checked_mul(usize::from(info.height)) else {
        return false;
    };
    buf.resize(len, 0);
    if vm
        .native_memory()
        .try_read_into(info.image_ptr, buf)
        .is_none()
    {
        buf.clear();
        return false;
    }
    true
}

/// Clears the `cellInfo` field in a `GlyphInfo` record without freeing the glyph itself.
pub(crate) fn clear_glyph_cell_info<V: VM + ?Sized>(vm: &V, addr: i64) {
    if addr == 0 {
        return;
    }
    let zeros = [0u8; NATIVE_ADDRESS_SIZE];
    if let Some(cell_addr) = addr.checked_add(CACHE_CELL_OFFSET) {
        vm.native_memory().write_bytes(cell_addr, &zeros);
    }
}

#[intrinsic_method("sun/font/StrikeCache.freeIntMemory([IJ)V", Any)]
pub fn free_int_memory<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let glyph_ptrs = parameters.pop()?;
    let vm = thread.vm()?;
    if p_context != 0
        && let Ok(engine) = FontEngine::for_vm(vm.as_ref())
    {
        engine.remove_context(p_context);
    }
    if glyph_ptrs.is_null() {
        return Ok(None);
    }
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
    let p_context = parameters.pop_long()?;
    let glyph_ptrs = parameters.pop()?;
    let vm = thread.vm()?;
    if p_context != 0
        && let Ok(engine) = FontEngine::for_vm(vm.as_ref())
    {
        engine.remove_context(p_context);
    }
    if glyph_ptrs.is_null() {
        return Ok(None);
    }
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

    #[tokio::test]
    async fn test_write_and_read_glyph_info_roundtrip() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let pixels = vec![0x10u8, 0x80, 0xFF, 0x40];
        let ptr = write_glyph_info(vm.as_ref(), 7.5, 0.0, 2, 2, 2, 1.0, -9.0, &pixels)?;
        let info = read_glyph_info(vm.as_ref(), ptr).expect("glyph info");
        assert!((info.advance_x - 7.5).abs() < 1e-6);
        assert_eq!(info.width, 2);
        assert_eq!(info.height, 2);
        assert_eq!(info.row_bytes, 2);
        assert!((info.top_left_x - 1.0).abs() < 1e-6);
        assert!((info.top_left_y + 9.0).abs() < 1e-6);
        assert_eq!(read_glyph_pixels(vm.as_ref(), &info), Some(pixels));
        vm.native_memory().free(ptr);
        Ok(())
    }

    #[tokio::test]
    async fn test_glyph_pixel_readers_and_clear_cell_info() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;

        assert!(read_glyph_info(vm.as_ref(), 0).is_none());
        let empty_ptr = write_glyph_info(vm.as_ref(), 5.0, 0.0, 0, 0, 0, 0.0, 0.0, &[])?;
        let empty_info = read_glyph_info(vm.as_ref(), empty_ptr).expect("empty info");
        assert_eq!(0, empty_info.image_ptr);
        assert!(read_glyph_pixels(vm.as_ref(), &empty_info).is_none());
        let mut scratch = Vec::new();
        assert!(!read_glyph_pixels_into(
            vm.as_ref(),
            &empty_info,
            &mut scratch
        ));

        let pixels = vec![10u8, 20, 30, 40];
        let ptr = write_glyph_info(vm.as_ref(), 8.0, 0.0, 2, 2, 2, 0.0, -8.0, &pixels)?;
        let info = read_glyph_info(vm.as_ref(), ptr).expect("info");
        assert!(read_glyph_pixels_into(vm.as_ref(), &info, &mut scratch));
        assert_eq!(pixels, scratch);

        let mut bad_info = info;
        bad_info.image_ptr = 0x7FFF_0000;
        assert!(!read_glyph_pixels_into(
            vm.as_ref(),
            &bad_info,
            &mut scratch
        ));
        assert_eq!(scratch, [] as [u8; 0]);

        clear_glyph_cell_info(vm.as_ref(), 0);
        clear_glyph_cell_info(vm.as_ref(), ptr);
        vm.native_memory().free(empty_ptr);
        vm.native_memory().free(ptr);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_memory_pointers_and_null_description() -> Result<()> {
        use crate::sun::font::engine::{
            AA_ON, FM_OFF, FontFace, IDENTITY_2X2, ScalerContext, TEST_FONT,
        };

        let (vm, thread) = crate::test::thread().await?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("face"));
        let make_ctx = || {
            Arc::new(ScalerContext {
                face: Arc::clone(&face),
                glyph_tx: [12.0, 0.0, 0.0, 12.0],
                inv_dev_tx: IDENTITY_2X2,
                aa_hint: AA_ON,
                fm_hint: FM_OFF,
                boldness: 1.0,
                italic: 0.0,
            })
        };
        let ctx1 = engine.insert_context(make_ctx());
        let ctx2 = engine.insert_context(make_ctx());

        let invisible = invisible_glyph_pointer(vm.as_ref())?;
        let ptr1 = write_glyph_info(vm.as_ref(), 6.0, 0.0, 1, 1, 1, 0.0, 0.0, &[255])?;
        let ptr2 = write_glyph_info(vm.as_ref(), 6.0, 0.0, 1, 1, 1, 0.0, 0.0, &[255])?;
        let long_ptrs = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0i64, invisible, ptr1]),
        );
        free_long_memory(
            thread.clone(),
            Parameters::new(vec![long_ptrs, Value::Long(ctx1)]),
        )?;
        assert!(engine.get_context(ctx1).is_none());

        free_long_pointer(
            thread.clone(),
            Parameters::new(vec![Value::Long(invisible)]),
        )?;
        free_long_pointer(thread.clone(), Parameters::new(vec![Value::Long(ptr2)]))?;

        let int_ptrs = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0i32, 12_345i32]),
        );
        free_int_memory(
            thread.clone(),
            Parameters::new(vec![int_ptrs, Value::Long(ctx2)]),
        )?;
        assert!(engine.get_context(ctx2).is_none());
        free_int_pointer(thread, Parameters::new(vec![Value::Int(12_345)]))?;

        let (_vm21, thread21) = crate::test::java21_thread().await?;
        assert_eq!(
            None,
            get_glyph_cache_description(thread21, Parameters::new(vec![Value::Object(None)]))?
        );
        Ok(())
    }
}
