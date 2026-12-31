use crate::bounds;
use flate2::{Decompress, FlushDecompress};
use portable_atomic::AtomicI64;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Maximum per-thread scratch buffer capacity retained between `Inflater` calls (64 KiB).
const MAX_RETAINED_SCRATCH_BYTES: usize = 65_536;

thread_local! {
    static INFLATE_SCRATCH: RefCell<(Vec<u8>, Vec<u8>)> =
        const { RefCell::new((Vec::new(), Vec::new())) };
}

const ADLER32_MOD: u32 = 65_521;

/// Updates a running Adler-32 checksum over `data` (RFC 1950).
#[must_use]
fn update_adler32(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = adler & 0xffff;
    let mut s2 = (adler >> 16) & 0xffff;
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            s1 += u32::from(byte);
            s2 += s1;
        }
        s1 %= ADLER32_MOD;
        s2 %= ADLER32_MOD;
    }
    (s2 << 16) | s1
}

/// Inflater context containing the decompressor and its mode
struct InflaterContext {
    decompress: Decompress,
    zlib_header: bool,           // true = expects zlib header, false = raw deflate
    needs_dict: bool,            // true = currently waiting for dictionary to be set
    adler32: u32,                // running Adler-32 checksum (or required dictionary checksum)
    reset_adler_on_output: bool, // reset Adler-32 to 1 on first decompressed output after dict
}

/// Per-VM storage for Inflater (decompression) contexts.
struct InflaterState {
    handles: RwLock<HashMap<i64, InflaterContext>>,
    next_id: AtomicI64,
}

fn checked_array_end(offset: usize, len: usize, array_len: usize) -> Result<usize> {
    let Some(end) = offset.checked_add(len) else {
        return Err(ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
            index: i32::MAX,
            length: array_len,
        }
        .into());
    };
    if offset > array_len || end > array_len {
        return Err(ristretto_types::JavaError::ArrayIndexOutOfBoundsException {
            index: i32::try_from(end).unwrap_or(i32::MAX),
            length: array_len,
        }
        .into());
    }
    Ok(end)
}

fn copy_output_bytes(
    output_bytes: &mut [i8],
    offset: usize,
    output_buffer: &[u8],
    bytes_written: usize,
) -> Result<()> {
    let output_end = checked_array_end(offset, bytes_written, output_bytes.len())?;
    let output = bounds::range_mut(output_bytes, offset..output_end, "Inflater output")?;
    let source = bounds::range_to(output_buffer, ..bytes_written, "Inflater output buffer")?;
    for (slot, byte) in output.iter_mut().zip(source) {
        *slot = i8::from_ne_bytes(byte.to_ne_bytes());
    }
    Ok(())
}

impl InflaterState {
    fn new() -> Self {
        Self {
            handles: RwLock::new(HashMap::new()),
            next_id: AtomicI64::new(1),
        }
    }
}

fn get_inflater_state<T: Thread + 'static>(thread: &Arc<T>) -> Result<Arc<InflaterState>> {
    let vm = thread.vm()?;
    vm.resource_manager().get_or_init(InflaterState::new)
}

#[intrinsic_method("java/util/zip/Inflater.end(J)V", Any)]
pub fn end<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let state = get_inflater_state(&thread)?;
    let mut guard = state.handles.write();
    guard.remove(&handle);
    Ok(None)
}

#[intrinsic_method("java/util/zip/Inflater.getAdler(J)I", Any)]
pub fn get_adler<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let state = get_inflater_state(&thread)?;
    let guard = state.handles.read();
    let Some(context) = guard.get(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Inflater has been closed".to_string(),
        )
        .into());
    };
    Ok(Some(Value::Int(context.adler32.cast_signed())))
}

fn read_input_array_into(
    input_ref: Option<ristretto_classloader::GcObject>,
    input_off: usize,
    input_len: usize,
    dest: &mut Vec<u8>,
) -> Result<()> {
    let Some(input_ref) = input_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "input array is null".to_string(),
        ))
        .into());
    };
    dest.clear();
    if input_len == 0 {
        return Ok(());
    }
    let guard = input_ref.as_reference()?;
    let bytes = guard.as_byte_vec_ref()?;
    let input_end = checked_array_end(input_off, input_len, bytes.len())?;
    let slice = bounds::range(bytes, input_off..input_end, "Inflater input")?;
    dest.reserve(slice.len());
    dest.extend(slice.iter().map(|b| {
        #[expect(clippy::cast_sign_loss)]
        let v = *b as u8;
        v
    }));
    Ok(())
}

fn inflate_core_into<T: Thread + 'static>(
    thread: &Arc<T>,
    handle: i64,
    input_bytes: &[u8],
    output_len: usize,
    output_buffer: &mut Vec<u8>,
) -> Result<(usize, i64)> {
    let state = get_inflater_state(thread)?;
    let mut guard = state.handles.write();
    let Some(context) = guard.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Inflater has been closed".to_string(),
        )
        .into());
    };

    output_buffer.clear();
    output_buffer.resize(output_len, 0);
    let before_in = context.decompress.total_in();
    let before_out = context.decompress.total_out();
    let result = context
        .decompress
        .decompress(input_bytes, output_buffer, FlushDecompress::None);

    let (status, need_dict) = match result {
        Ok(status) => (Some(status), false),
        Err(error) => {
            if let Some(dict_adler) = error.needs_dictionary() {
                context.needs_dict = true;
                context.adler32 = dict_adler;
                (None, true)
            } else {
                return Err(ristretto_types::Error::InternalError(format!(
                    "Decompression error: {error}"
                )));
            }
        }
    };

    #[expect(clippy::cast_possible_wrap)]
    let bytes_read = (context.decompress.total_in() - before_in) as i64;
    #[expect(clippy::cast_possible_wrap)]
    let bytes_written = (context.decompress.total_out() - before_out) as i64;
    let finished = matches!(status, Some(flate2::Status::StreamEnd));

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let written = bytes_written as usize;
    if written > 0 {
        if context.reset_adler_on_output {
            context.adler32 = 1;
            context.reset_adler_on_output = false;
        }
        let slice = bounds::range_to(output_buffer, ..written, "Inflater adler32 output")?;
        context.adler32 = update_adler32(context.adler32, slice);
    }

    let mut packed: i64 = (bytes_read & 0x7fff_ffff) | ((bytes_written & 0x7fff_ffff) << 31);
    if finished {
        packed |= 1i64 << 62;
    }
    if need_dict {
        packed |= 1i64 << 63;
    }
    Ok((written, packed))
}

fn trim_scratch(buf: &mut Vec<u8>) {
    buf.clear();
    if buf.capacity() > MAX_RETAINED_SCRATCH_BYTES {
        buf.shrink_to(MAX_RETAINED_SCRATCH_BYTES);
    }
}

struct InflateScratchGuard<'a> {
    scratch: std::cell::RefMut<'a, (Vec<u8>, Vec<u8>)>,
}

impl Drop for InflateScratchGuard<'_> {
    fn drop(&mut self) {
        trim_scratch(&mut self.scratch.0);
        trim_scratch(&mut self.scratch.1);
    }
}

fn read_input_array(
    input_ref: Option<ristretto_classloader::GcObject>,
    input_off: usize,
    input_len: usize,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    read_input_array_into(input_ref, input_off, input_len, &mut out)?;
    Ok(out)
}

fn inflate_core<T: Thread + 'static>(
    thread: &Arc<T>,
    handle: i64,
    input_bytes: &[u8],
    output_len: usize,
) -> Result<(Vec<u8>, usize, i64)> {
    let mut output_buffer = Vec::new();
    let (written, packed) =
        inflate_core_into(thread, handle, input_bytes, output_len, &mut output_buffer)?;
    Ok((output_buffer, written, packed))
}

#[intrinsic_method(
    "java/util/zip/Inflater.inflateBufferBuffer(JJIJI)J",
    GreaterThan(JAVA_8)
)]
pub fn inflate_buffer_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let output_len = parameters.pop_int()?;
    let output_addr = parameters.pop_long()?;
    let input_len = parameters.pop_int()?;
    let input_addr = parameters.pop_long()?;
    let handle = parameters.pop_long()?;

    #[expect(clippy::cast_sign_loss)]
    let output_len = if output_len > 0 {
        output_len as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let input_len = if input_len > 0 { input_len as usize } else { 0 };

    let vm = thread.vm()?;
    let input_bytes = if input_len == 0 {
        Vec::new()
    } else {
        crate::foreign_memory::read_bytes(vm.native_memory(), input_addr, input_len)?
    };
    let (output_buffer, bytes_written, packed) =
        inflate_core(&thread, handle, &input_bytes, output_len)?;
    if bytes_written > 0 {
        let slice = bounds::range_to(&output_buffer, ..bytes_written, "Inflater direct output")?;
        crate::foreign_memory::write_bytes(vm.native_memory(), output_addr, slice)?;
    }
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method(
    "java/util/zip/Inflater.inflateBufferBytes(JJI[BII)J",
    GreaterThan(JAVA_8)
)]
pub fn inflate_buffer_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let output_len = parameters.pop_int()?;
    let output_off = parameters.pop_int()?;
    let output_ref = parameters.pop_reference()?;
    let input_len = parameters.pop_int()?;
    let input_addr = parameters.pop_long()?;
    let handle = parameters.pop_long()?;

    #[expect(clippy::cast_sign_loss)]
    let output_len = if output_len > 0 {
        output_len as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let output_off = if output_off > 0 {
        output_off as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let input_len = if input_len > 0 { input_len as usize } else { 0 };

    let vm = thread.vm()?;
    let input_bytes = if input_len == 0 {
        Vec::new()
    } else {
        crate::foreign_memory::read_bytes(vm.native_memory(), input_addr, input_len)?
    };
    let (output_buffer, bytes_written, packed) =
        inflate_core(&thread, handle, &input_bytes, output_len)?;
    if bytes_written > 0 {
        let Some(output_ref) = output_ref else {
            return Err(ristretto_types::JavaError::NullPointerException(Some(
                "output array is null".to_string(),
            ))
            .into());
        };
        let mut guard = output_ref.as_reference_mut()?;
        let output_bytes = guard.as_byte_vec_mut()?;
        copy_output_bytes(output_bytes, output_off, &output_buffer, bytes_written)?;
    }
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method(
    "java/util/zip/Inflater.inflateBytesBuffer(J[BIIJI)J",
    GreaterThan(JAVA_8)
)]
pub fn inflate_bytes_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let output_len = parameters.pop_int()?;
    let output_addr = parameters.pop_long()?;
    let input_len = parameters.pop_int()?;
    let input_off = parameters.pop_int()?;
    let input_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;

    #[expect(clippy::cast_sign_loss)]
    let output_len = if output_len > 0 {
        output_len as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let input_len = if input_len > 0 { input_len as usize } else { 0 };
    #[expect(clippy::cast_sign_loss)]
    let input_off = if input_off > 0 { input_off as usize } else { 0 };

    let input_bytes = read_input_array(input_ref, input_off, input_len)?;
    let (output_buffer, bytes_written, packed) =
        inflate_core(&thread, handle, &input_bytes, output_len)?;
    if bytes_written > 0 {
        let vm = thread.vm()?;
        let slice = bounds::range_to(&output_buffer, ..bytes_written, "Inflater direct output")?;
        crate::foreign_memory::write_bytes(vm.native_memory(), output_addr, slice)?;
    }
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method("java/util/zip/Inflater.inflateBytes(J[BII)I", LessThanOrEqual(JAVA_8))]
pub fn inflate_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let output_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;
    let inflater = parameters.pop()?;

    let Some(output_ref) = output_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "output array is null".to_string(),
        ))
        .into());
    };

    if len <= 0 {
        return Ok(Some(Value::Int(0)));
    }

    #[expect(clippy::cast_sign_loss)]
    let off = off as usize;
    #[expect(clippy::cast_sign_loss)]
    let len = len as usize;

    let (input_ref, input_off, input_len) = {
        let inflater = inflater.as_object_ref()?;
        (
            inflater.value("buf")?,
            usize::try_from(inflater.value("off")?.as_i32()?)?,
            usize::try_from(inflater.value("len")?.as_i32()?)?,
        )
    };
    let input_bytes = if input_ref.is_null() || input_len == 0 {
        Vec::new()
    } else {
        let input = input_ref.as_byte_vec_ref()?;
        let input_end = checked_array_end(input_off, input_len, input.len())?;
        bounds::range(&input, input_off..input_end, "Inflater input")?
            .iter()
            .map(|byte| byte.to_ne_bytes()[0])
            .collect::<Vec<_>>()
    };

    let state = get_inflater_state(&thread)?;
    let mut guard = state.handles.write();
    let Some(context) = guard.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Inflater has been closed".to_string(),
        )
        .into());
    };

    let mut output_buffer = vec![0u8; len];
    let before_in = context.decompress.total_in();
    let before_out = context.decompress.total_out();
    let result =
        context
            .decompress
            .decompress(&input_bytes, &mut output_buffer, FlushDecompress::None);
    let (status, need_dict) = match result {
        Ok(status) => (Some(status), false),
        Err(error) => {
            if let Some(dict_adler) = error.needs_dictionary() {
                context.needs_dict = true;
                context.adler32 = dict_adler;
                (None, true)
            } else {
                return Err(ristretto_types::Error::InternalError(format!(
                    "Decompression error: {error}"
                )));
            }
        }
    };

    #[expect(clippy::cast_possible_truncation)]
    let bytes_read = (context.decompress.total_in() - before_in) as usize;
    #[expect(clippy::cast_possible_truncation)]
    let bytes_written = (context.decompress.total_out() - before_out) as usize;
    let finished = matches!(status, Some(flate2::Status::StreamEnd));

    if bytes_written > 0 {
        if context.reset_adler_on_output {
            context.adler32 = 1;
            context.reset_adler_on_output = false;
        }
        let slice = bounds::range_to(&output_buffer, ..bytes_written, "Inflater adler32 output")?;
        context.adler32 = update_adler32(context.adler32, slice);
    }

    // Copy output to array
    if bytes_written > 0 {
        let mut guard = output_ref.as_reference_mut()?;
        let output_bytes = guard.as_byte_vec_mut()?;
        copy_output_bytes(output_bytes, off, &output_buffer, bytes_written)?;
    }

    {
        let mut inflater = inflater.as_object_mut()?;
        let next_input_off = input_off.checked_add(bytes_read).ok_or_else(|| {
            ristretto_types::Error::InternalError("Inflater input offset overflow".to_string())
        })?;
        let remaining = input_len.checked_sub(bytes_read).ok_or_else(|| {
            ristretto_types::Error::InternalError(
                "Inflater consumed more bytes than were available".to_string(),
            )
        })?;
        inflater.set_value("off", Value::Int(i32::try_from(next_input_off)?))?;
        inflater.set_value("len", Value::Int(i32::try_from(remaining)?))?;
        inflater.set_value("finished", Value::from(finished))?;
        inflater.set_value("needDict", Value::from(need_dict))?;
    }

    #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(bytes_written as i32)))
}

#[intrinsic_method(
    "java/util/zip/Inflater.inflateBytesBytes(J[BII[BII)J",
    GreaterThan(JAVA_8)
)]
pub fn inflate_bytes_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let output_len_i32 = parameters.pop_int()?;
    let output_off_i32 = parameters.pop_int()?;
    let output_ref = parameters.pop_reference()?;
    let input_len_i32 = parameters.pop_int()?;
    let input_off_i32 = parameters.pop_int()?;
    let input_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;

    #[expect(clippy::cast_sign_loss)]
    let output_len = if output_len_i32 >= 0 {
        output_len_i32 as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let output_off = if output_off_i32 >= 0 {
        output_off_i32 as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let input_len = if input_len_i32 >= 0 {
        input_len_i32 as usize
    } else {
        0
    };
    #[expect(clippy::cast_sign_loss)]
    let input_off = if input_off_i32 >= 0 {
        input_off_i32 as usize
    } else {
        0
    };

    INFLATE_SCRATCH.with(|cell| {
        let mut guard = InflateScratchGuard {
            scratch: cell.borrow_mut(),
        };
        let (scratch_in, scratch_out) = &mut *guard.scratch;
        read_input_array_into(input_ref, input_off, input_len, scratch_in)?;
        let (bytes_written, packed) =
            inflate_core_into(&thread, handle, scratch_in, output_len, scratch_out)?;

        if bytes_written > 0 {
            let Some(output_ref) = output_ref else {
                return Err(ristretto_types::JavaError::NullPointerException(Some(
                    "output array is null".to_string(),
                ))
                .into());
            };
            let mut output_guard = output_ref.as_reference_mut()?;
            let output_bytes = output_guard.as_byte_vec_mut()?;
            copy_output_bytes(output_bytes, output_off, scratch_out, bytes_written)?;
        }
        Ok(Some(Value::Long(packed)))
    })
}

#[intrinsic_method("java/util/zip/Inflater.init(Z)J", Any)]
pub fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nowrap = parameters.pop_int()? != 0;

    // Create a new decompression context
    // nowrap=true means raw deflate (no zlib header)
    // nowrap=false means zlib format (with header)
    let zlib_header = !nowrap;
    let decompress = Decompress::new(zlib_header);
    let context = InflaterContext {
        decompress,
        zlib_header,
        needs_dict: false,
        adler32: 1,
        reset_adler_on_output: false,
    };

    // Store and return handle
    let state = get_inflater_state(&thread)?;
    let handle = state.next_id.fetch_add(1, Ordering::SeqCst);
    let mut guard = state.handles.write();
    guard.insert(handle, context);

    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("java/util/zip/Inflater.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/util/zip/Inflater.reset(J)V", Any)]
pub fn reset<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;

    let state = get_inflater_state(&thread)?;
    let mut guard = state.handles.write();
    let Some(context) = guard.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Inflater has been closed".to_string(),
        )
        .into());
    };

    context.decompress.reset(context.zlib_header);
    context.needs_dict = false;
    context.adler32 = 1;
    context.reset_adler_on_output = false;
    Ok(None)
}

#[intrinsic_method("java/util/zip/Inflater.setDictionary(J[BII)V", Any)]
pub fn set_dictionary<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let dict_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;

    #[expect(clippy::cast_sign_loss)]
    let off = if off >= 0 { off as usize } else { 0 };
    #[expect(clippy::cast_sign_loss)]
    let len = if len >= 0 { len as usize } else { 0 };

    // Get dictionary bytes
    let dict_bytes: Vec<u8> = {
        let Some(dict_ref) = dict_ref else {
            return Err(ristretto_types::JavaError::NullPointerException(Some(
                "dictionary array is null".to_string(),
            ))
            .into());
        };
        let guard = dict_ref.as_reference()?;
        let bytes = guard.as_byte_vec_ref()?;
        if len == 0 {
            Vec::new()
        } else {
            let end = checked_array_end(off, len, bytes.len())?;
            bounds::range(bytes, off..end, "Inflater dictionary")?
                .iter()
                .map(|b| {
                    #[expect(clippy::cast_sign_loss)]
                    let v = *b as u8;
                    v
                })
                .collect()
        }
    };

    // Set dictionary on the decompressor
    let state = get_inflater_state(&thread)?;
    let mut guard = state.handles.write();
    let Some(context) = guard.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Inflater has been closed".to_string(),
        )
        .into());
    };

    if context.zlib_header && context.needs_dict {
        let dict_adler = update_adler32(1, &dict_bytes);
        if dict_adler != context.adler32 {
            return Err(ristretto_types::JavaError::IllegalArgumentException(
                "invalid dictionary checksum".to_string(),
            )
            .into());
        }
    }
    // Set the dictionary; this may fail if the stream hasn't requested a dictionary yet.
    // We ignore errors here since the Java API doesn't throw on setDictionary when not needed.
    if context.decompress.set_dictionary(&dict_bytes).is_ok() {
        context.adler32 = update_adler32(1, &dict_bytes);
        context.reset_adler_on_output = true;
    }
    context.needs_dict = false;

    Ok(None)
}

#[intrinsic_method(
    "java/util/zip/Inflater.setDictionaryBuffer(JJI)V",
    GreaterThan(JAVA_8)
)]
pub fn set_dictionary_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let addr = parameters.pop_long()?;
    let handle = parameters.pop_long()?;

    if len <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let len = usize::try_from(len)?;
    let dict_bytes = crate::foreign_memory::read_bytes(vm.native_memory(), addr, len)?;

    let state = get_inflater_state(&thread)?;
    let mut guard = state.handles.write();
    let Some(context) = guard.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Inflater has been closed".to_string(),
        )
        .into());
    };

    if context.zlib_header && context.needs_dict {
        let dict_adler = update_adler32(1, &dict_bytes);
        if dict_adler != context.adler32 {
            return Err(ristretto_types::JavaError::IllegalArgumentException(
                "invalid dictionary checksum".to_string(),
            )
            .into());
        }
    }
    if context.decompress.set_dictionary(&dict_bytes).is_ok() {
        context.adler32 = update_adler32(1, &dict_bytes);
        context.reset_adler_on_output = true;
    }
    context.needs_dict = false;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress, Status};
    use ristretto_classloader::{Object, Reference};

    #[tokio::test]
    async fn test_init_and_end() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // Test init with nowrap = false
        let mut parameters = Parameters::default();
        parameters.push_int(0); // nowrap = false
        let result = init(thread.clone(), parameters)?;
        let handle = result.expect("handle").as_i64()?;
        assert!(handle > 0);

        // Test end
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        let result = end(thread, parameters)?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_get_adler() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut init_params = Parameters::default();
        init_params.push_int(0); // nowrap = false (zlib)
        let handle = init(thread.clone(), init_params)?
            .expect("handle")
            .as_i64()?;

        // Newly initialized inflater has Adler-32 = 1.
        let initial = get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(Some(Value::Int(1)), initial);

        // Inflate zlib-compressed data and verify getAdler matches the decompressed payload.
        let expected = b"Hello, Adler-32 checksum!";
        let mut compress = Compress::new(Compression::default(), true);
        let mut compressed = vec![0u8; 256];
        let status = compress
            .compress(expected, &mut compressed, FlushCompress::Finish)
            .expect("compress");
        assert!(matches!(status, Status::StreamEnd));
        let compressed_len = usize::try_from(compress.total_out())?;
        let (out, written, _) = inflate_core(
            &thread,
            handle,
            compressed.get(..compressed_len).expect("compressed slice"),
            expected.len(),
        )?;
        assert_eq!(out.get(..written).expect("written slice"), expected);

        let expected_adler = update_adler32(1, expected).cast_signed();
        let actual = get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(Some(Value::Int(expected_adler)), actual);

        // Reset restores Adler-32 back to 1.
        reset(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        let after_reset = get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(Some(Value::Int(1)), after_reset);

        end(thread, Parameters::new(vec![Value::Long(handle)]))?;
        Ok(())
    }

    #[tokio::test]
    async fn test_get_adler_preset_dictionary() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let dict = b"shared-dictionary-prefix-data";
        let payload = b"shared-dictionary-prefix-data followed by unique suffix";

        let mut compress = Compress::new(Compression::default(), true);
        compress.set_dictionary(dict).expect("set compress dict");
        let mut compressed = vec![0u8; 256];
        let status = compress
            .compress(payload, &mut compressed, FlushCompress::Finish)
            .expect("compress with dict");
        assert!(matches!(status, Status::StreamEnd));
        let compressed_len = usize::try_from(compress.total_out())?;

        let handle = init(thread.clone(), Parameters::new(vec![Value::Int(0)]))?
            .expect("handle")
            .as_i64()?;

        // First inflate signals needsDictionary and records the dictionary Adler-32.
        let (_, written, packed) = inflate_core(
            &thread,
            handle,
            compressed.get(..compressed_len).expect("compressed slice"),
            payload.len(),
        )?;
        assert_eq!(written, 0);
        assert_ne!(packed & (1i64 << 63), 0);

        let expected_dict_adler = update_adler32(1, dict).cast_signed();
        let reported_dict_adler =
            get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(Some(Value::Int(expected_dict_adler)), reported_dict_adler);

        // Wrong dictionary throws IllegalArgumentException.
        let wrong_bytes: Vec<i8> = b"wrong-dict".iter().map(|b| b.cast_signed()).collect();
        let wrong_arr = Value::new_object(vm.garbage_collector(), Reference::from(wrong_bytes));
        let wrong_res = set_dictionary(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(handle),
                wrong_arr,
                Value::Int(0),
                Value::Int(10),
            ]),
        );
        assert!(matches!(
            wrong_res,
            Err(ristretto_types::Error::JavaError(
                ristretto_types::JavaError::IllegalArgumentException(_)
            ))
        ));

        // Correct dictionary allows decompression to finish and updates Adler-32 to payload.
        let dict_i8: Vec<i8> = dict.iter().map(|b| b.cast_signed()).collect();
        let dict_arr = Value::new_object(vm.garbage_collector(), Reference::from(dict_i8));
        set_dictionary(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(handle),
                dict_arr,
                Value::Int(0),
                Value::Int(i32::try_from(dict.len())?),
            ]),
        )?;
        let bytes_read = usize::try_from(packed & 0x7fff_ffff)?;
        let (out, written, _) = inflate_core(
            &thread,
            handle,
            compressed
                .get(bytes_read..compressed_len)
                .expect("remaining compressed slice"),
            payload.len(),
        )?;
        assert_eq!(out.get(..written).expect("written slice"), payload);

        let expected_payload_adler = update_adler32(1, payload).cast_signed();
        let actual_adler = get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(Some(Value::Int(expected_payload_adler)), actual_adler);

        end(thread, Parameters::new(vec![Value::Long(handle)]))?;
        Ok(())
    }

    #[tokio::test]
    async fn test_inflate_buffer_buffer() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut init_params = Parameters::default();
        init_params.push_int(1); // nowrap = true
        let handle = init(thread.clone(), init_params)?
            .expect("handle")
            .as_i64()?;

        let expected = b"Direct buffer inflate test!";
        let mut compress = Compress::new(Compression::default(), false);
        let mut compressed = vec![0u8; 256];
        let status = compress
            .compress(expected, &mut compressed, FlushCompress::Finish)
            .expect("compress");
        assert!(matches!(status, Status::StreamEnd));
        #[expect(clippy::cast_possible_truncation)]
        let compressed_len = compress.total_out() as usize;

        let in_addr = vm
            .native_memory()
            .allocate(compressed_len)
            .expect("allocate in_addr");
        vm.native_memory().write_bytes(
            in_addr,
            compressed.get(..compressed_len).expect("compressed slice"),
        );
        let out_addr = vm
            .native_memory()
            .allocate(expected.len())
            .expect("allocate out_addr");

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_long(in_addr);
        parameters.push_int(i32::try_from(compressed_len)?);
        parameters.push_long(out_addr);
        parameters.push_int(i32::try_from(expected.len())?);

        let packed = inflate_buffer_buffer(thread.clone(), parameters)?
            .expect("packed")
            .as_i64()?;
        let written = usize::try_from((packed >> 31) & 0x7fff_ffff)?;
        assert_eq!(written, expected.len());
        assert_ne!(packed & (1i64 << 62), 0);
        assert_eq!(vm.native_memory().read_bytes(out_addr, written), expected);

        vm.native_memory().free(in_addr);
        vm.native_memory().free(out_addr);
        let mut end_params = Parameters::default();
        end_params.push_long(handle);
        end(thread, end_params)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_inflate_buffer_bytes() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut init_params = Parameters::default();
        init_params.push_int(1); // nowrap = true
        let handle = init(thread.clone(), init_params)?
            .expect("handle")
            .as_i64()?;

        let expected = b"Buffer to bytes inflate!";
        let mut compress = Compress::new(Compression::default(), false);
        let mut compressed = vec![0u8; 256];
        let status = compress
            .compress(expected, &mut compressed, FlushCompress::Finish)
            .expect("compress");
        assert!(matches!(status, Status::StreamEnd));
        #[expect(clippy::cast_possible_truncation)]
        let compressed_len = compress.total_out() as usize;

        let in_addr = vm
            .native_memory()
            .allocate(compressed_len)
            .expect("allocate in_addr");
        vm.native_memory().write_bytes(
            in_addr,
            compressed.get(..compressed_len).expect("compressed slice"),
        );
        let out_arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i8; 64]));
        let Value::Object(out_ref) = out_arr.clone() else {
            return Err(ristretto_types::Error::InternalError(
                "expected byte array object".to_string(),
            ));
        };

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_long(in_addr);
        parameters.push_int(i32::try_from(compressed_len)?);
        parameters.push_reference(out_ref);
        parameters.push_int(0);
        parameters.push_int(64);

        let packed = inflate_buffer_bytes(thread.clone(), parameters)?
            .expect("packed")
            .as_i64()?;
        let written = usize::try_from((packed >> 31) & 0x7fff_ffff)?;
        assert_eq!(written, expected.len());
        let actual: Vec<u8> = out_arr
            .as_byte_vec_ref()?
            .get(..written)
            .expect("written slice")
            .iter()
            .map(|b| b.cast_unsigned())
            .collect();
        assert_eq!(actual, expected);

        vm.native_memory().free(in_addr);
        let mut end_params = Parameters::default();
        end_params.push_long(handle);
        end(thread, end_params)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_inflate_bytes_buffer() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut init_params = Parameters::default();
        init_params.push_int(1); // nowrap = true
        let handle = init(thread.clone(), init_params)?
            .expect("handle")
            .as_i64()?;

        let expected = b"Bytes to buffer inflate!";
        let mut compress = Compress::new(Compression::default(), false);
        let mut compressed = vec![0u8; 256];
        let status = compress
            .compress(expected, &mut compressed, FlushCompress::Finish)
            .expect("compress");
        assert!(matches!(status, Status::StreamEnd));
        #[expect(clippy::cast_possible_truncation)]
        let compressed_len = compress.total_out() as usize;

        let in_vec: Vec<i8> = compressed
            .get(..compressed_len)
            .expect("compressed slice")
            .iter()
            .map(|b| b.cast_signed())
            .collect();
        let in_arr = Value::new_object(vm.garbage_collector(), Reference::from(in_vec));
        let Value::Object(in_ref) = in_arr else {
            return Err(ristretto_types::Error::InternalError(
                "expected byte array object".to_string(),
            ));
        };
        let out_addr = vm
            .native_memory()
            .allocate(expected.len())
            .expect("allocate out_addr");

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_reference(in_ref);
        parameters.push_int(0);
        parameters.push_int(i32::try_from(compressed_len)?);
        parameters.push_long(out_addr);
        parameters.push_int(i32::try_from(expected.len())?);

        let packed = inflate_bytes_buffer(thread.clone(), parameters)?
            .expect("packed")
            .as_i64()?;
        let written = usize::try_from((packed >> 31) & 0x7fff_ffff)?;
        assert_eq!(written, expected.len());
        assert_eq!(vm.native_memory().read_bytes(out_addr, written), expected);

        vm.native_memory().free(out_addr);
        let mut end_params = Parameters::default();
        end_params.push_long(handle);
        end(thread, end_params)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_inflate_bytes() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;

        // Create an inflater
        let mut parameters = Parameters::default();
        parameters.push_int(1); // nowrap = true (raw DEFLATE, as used by ZIP entries)
        let result = init(thread.clone(), parameters)?;
        let handle = result.expect("handle").as_i64()?;

        let expected = b"Hello, World!";
        let mut compressor = Compress::new(Compression::default(), false);
        let mut compressed = vec![0u8; 100];
        let status = compressor
            .compress(expected, &mut compressed, FlushCompress::Finish)
            .expect("compress test input");
        assert_eq!(Status::StreamEnd, status);
        compressed.truncate(usize::try_from(compressor.total_out())?);

        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let compressed_len = compressed.len();
        let compressed = compressed
            .into_iter()
            .map(u8::cast_signed)
            .collect::<Vec<_>>();
        let compressed = Value::new_object(gc, Reference::from(compressed));

        let mut inflater_object = Object::new(thread.class("java/util/zip/Inflater").await?)?;
        inflater_object.set_value("buf", compressed)?;
        inflater_object.set_value("off", Value::Int(0))?;
        inflater_object.set_value("len", Value::Int(i32::try_from(compressed_len)?))?;
        let inflater = Value::new_object(gc, Reference::Object(inflater_object));

        // Create output array
        let output_bytes: Vec<i8> = vec![0i8; 100];
        let output = Value::new_object(gc, Reference::from(output_bytes));

        let mut parameters = Parameters::default();
        parameters.push(inflater.clone());
        parameters.push_long(handle);
        parameters.push(output.clone());
        parameters.push_int(0); // offset
        parameters.push_int(100); // length

        let result = inflate_bytes(thread.clone(), parameters)?;
        let bytes_written = result.expect("bytes_written").as_i32()?;
        assert_eq!(i32::try_from(expected.len())?, bytes_written);
        let output = output.as_byte_vec_ref()?;
        let actual = output
            .iter()
            .take(expected.len())
            .map(|byte| byte.cast_unsigned())
            .collect::<Vec<_>>();
        assert_eq!(expected, actual.as_slice());

        let inflater = inflater.as_object_ref()?;
        assert_eq!(
            Value::Int(i32::try_from(compressed_len)?),
            inflater.value("off")?
        );
        assert_eq!(Value::Int(0), inflater.value("len")?);
        assert_eq!(Value::from(true), inflater.value("finished")?);
        assert_eq!(Value::from(false), inflater.value("needDict")?);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_reset() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // First create an inflater
        let mut parameters = Parameters::default();
        parameters.push_int(0); // nowrap = false
        let result = init(thread.clone(), parameters)?;
        let handle = result.expect("handle").as_i64()?;

        // Test reset
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        let result = reset(thread.clone(), parameters)?;
        assert!(result.is_none());

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_set_dictionary() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        // First create a valid inflater
        let mut init_params = Parameters::default();
        init_params.push_int(0); // nowrap = false
        let result = init(thread.clone(), init_params).expect("init");
        let handle = result.expect("handle").as_i64().expect("handle value");

        // Create dictionary array
        let dict_bytes: Vec<i8> = b"dictionary".iter().map(|b| (*b).cast_signed()).collect();
        let dict_ref = Reference::from(dict_bytes);
        let vm = thread.vm().expect("vm");
        let gc = vm.garbage_collector();
        let dict_value = Value::new_object(gc, dict_ref);
        let Value::Object(dict_wrapped) = dict_value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_reference(dict_wrapped);
        parameters.push_int(0); // offset
        parameters.push_int(10); // length

        let result = set_dictionary(thread.clone(), parameters).expect("set_dictionary");
        assert!(result.is_none());

        // Cleanup
        let mut end_params = Parameters::default();
        end_params.push_long(handle);
        end(thread, end_params).expect("end");
    }

    #[tokio::test]
    async fn test_set_dictionary_null_array() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::default();
        parameters.push_long(1); // handle
        parameters.push(Value::Object(None)); // null dict array
        parameters.push_int(0); // offset
        parameters.push_int(0); // length
        let result = set_dictionary(thread, parameters);
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_dictionary_buffer() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut init_params = Parameters::default();
        init_params.push_int(0);
        let handle = init(thread.clone(), init_params)?
            .expect("handle")
            .as_i64()?;

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_long(0);
        parameters.push_int(0);
        let result = set_dictionary_buffer(thread.clone(), parameters)?;
        assert!(result.is_none());

        let mut end_params = Parameters::default();
        end_params.push_long(handle);
        end(thread, end_params)?;
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_inflater_bytes_bytes_dict_buffer_and_error_paths() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        assert!(checked_array_end(usize::MAX, 1, 10).is_err());
        assert!(checked_array_end(5, 10, 10).is_err());

        // Compress with dictionary for setDictionaryBuffer & Java 8 inflateBytes
        let dict = b"inflater-dict-buf";
        let payload = b"inflater-dict-buf and trailing payload";
        let mut comp = Compress::new(Compression::default(), true);
        comp.set_dictionary(dict).expect("dict");
        let mut compressed = vec![0u8; 256];
        assert!(matches!(
            comp.compress(payload, &mut compressed, FlushCompress::Finish)
                .expect("compress"),
            Status::StreamEnd
        ));
        let clen = usize::try_from(comp.total_out())?;
        let comp_i8: Vec<i8> = compressed
            .get(..clen)
            .expect("slice")
            .iter()
            .map(|b| b.cast_signed())
            .collect();
        let comp_arr = Value::new_object(gc, Reference::from(comp_i8));
        let out_arr = Value::new_object(gc, Reference::from(vec![0i8; 128]));

        // 1. inflateBytesBytes with dictionary via setDictionaryBuffer (wrong then right)
        let h = init(thread.clone(), Parameters::new(vec![Value::Int(0)]))?
            .expect("h")
            .as_i64()?;
        let packed = inflate_bytes_bytes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(h),
                comp_arr.clone(),
                Value::Int(0),
                Value::Int(i32::try_from(clen)?),
                out_arr.clone(),
                Value::Int(0),
                Value::Int(128),
            ]),
        )?
        .expect("packed")
        .as_i64()?;
        assert_ne!(packed & (1i64 << 63), 0);

        let wrong_addr = vm.native_memory().allocate(4).expect("wrong");
        vm.native_memory().write_bytes(wrong_addr, b"nope");
        assert!(
            set_dictionary_buffer(
                thread.clone(),
                Parameters::new(vec![Value::Long(h), Value::Long(wrong_addr), Value::Int(4)]),
            )
            .is_err()
        );
        let dict_addr = vm.native_memory().allocate(dict.len()).expect("dict");
        vm.native_memory().write_bytes(dict_addr, dict);
        set_dictionary_buffer(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(h),
                Value::Long(dict_addr),
                Value::Int(i32::try_from(dict.len())?),
            ]),
        )?;
        let read_so_far = i32::try_from(packed & 0x7fff_ffff)?;
        let packed2 = inflate_bytes_bytes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(h),
                comp_arr.clone(),
                Value::Int(read_so_far),
                Value::Int(i32::try_from(clen)? - read_so_far),
                out_arr.clone(),
                Value::Int(0),
                Value::Int(128),
            ]),
        )?
        .expect("packed2")
        .as_i64()?;
        let written = usize::try_from((packed2 >> 31) & 0x7fff_ffff)?;
        assert_eq!(written, payload.len());
        assert_ne!(packed2 & (1i64 << 62), 0);

        // Null output array when data is written -> NPE
        let mut raw_comp = Compress::new(Compression::default(), false);
        let mut raw_out = vec![0u8; 64];
        let _ = raw_comp
            .compress(b"abc", &mut raw_out, FlushCompress::Finish)
            .expect("raw");
        let rlen = usize::try_from(raw_comp.total_out())?;
        let raw_i8: Vec<i8> = raw_out
            .get(..rlen)
            .expect("raw slice")
            .iter()
            .map(|b| b.cast_signed())
            .collect();
        let raw_arr = Value::new_object(gc, Reference::from(raw_i8));
        let h_raw = init(thread.clone(), Parameters::new(vec![Value::Int(1)]))?
            .expect("h_raw")
            .as_i64()?;
        assert!(
            inflate_bytes_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(h_raw),
                    raw_arr.clone(),
                    Value::Int(0),
                    Value::Int(i32::try_from(rlen)?),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                ]),
            )
            .is_err()
        );
        // Null input array -> NPE
        assert!(
            inflate_bytes_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(h_raw),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(4),
                    out_arr.clone(),
                    Value::Int(0),
                    Value::Int(16),
                ]),
            )
            .is_err()
        );
        // inflate_buffer_bytes with null output -> NPE
        let raw_addr = vm.native_memory().allocate(rlen).expect("raw_addr");
        vm.native_memory()
            .write_bytes(raw_addr, raw_out.get(..rlen).expect("raw"));
        reset(thread.clone(), Parameters::new(vec![Value::Long(h_raw)]))?;
        assert!(
            inflate_buffer_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(h_raw),
                    Value::Long(raw_addr),
                    Value::Int(i32::try_from(rlen)?),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                ]),
            )
            .is_err()
        );

        // Corrupt zlib stream -> InternalError("Decompression error")
        reset(thread.clone(), Parameters::new(vec![Value::Long(h)]))?;
        let bad_arr = Value::new_object(gc, Reference::from(vec![0x78i8, 0x00, 0x01, 0x02]));
        assert!(
            inflate_bytes_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(h),
                    bad_arr,
                    Value::Int(0),
                    Value::Int(4),
                    out_arr.clone(),
                    Value::Int(0),
                    Value::Int(16),
                ]),
            )
            .is_err()
        );

        // Closed handle errors across all ops
        end(thread.clone(), Parameters::new(vec![Value::Long(h)]))?;
        end(thread.clone(), Parameters::new(vec![Value::Long(h_raw)]))?;
        assert!(get_adler(thread.clone(), Parameters::new(vec![Value::Long(h)])).is_err());
        assert!(reset(thread.clone(), Parameters::new(vec![Value::Long(h)])).is_err());
        assert!(
            set_dictionary(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(h),
                    out_arr.clone(),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );
        assert!(
            set_dictionary_buffer(
                thread.clone(),
                Parameters::new(vec![Value::Long(h), Value::Long(dict_addr), Value::Int(4)]),
            )
            .is_err()
        );
        assert!(
            inflate_bytes_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(h),
                    comp_arr,
                    Value::Int(0),
                    Value::Int(4),
                    out_arr,
                    Value::Int(0),
                    Value::Int(16),
                ]),
            )
            .is_err()
        );

        // Java 8 inflateBytes: null output, len <= 0, needDict, corrupt stream, closed handle
        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let gc8 = thread8.vm()?.garbage_collector().clone();
        let h8 = init(thread8.clone(), Parameters::new(vec![Value::Int(0)]))?
            .expect("h8")
            .as_i64()?;
        let j8_input_bytes: Vec<i8> = compressed
            .get(..clen)
            .expect("slice")
            .iter()
            .map(|b| b.cast_signed())
            .collect();
        let j8_input_arr = Value::new_object(&gc8, Reference::from(j8_input_bytes));
        let mut inf8_obj = Object::new(thread8.class("java/util/zip/Inflater").await?)?;
        inf8_obj.set_value("buf", j8_input_arr)?;
        inf8_obj.set_value("off", Value::Int(0))?;
        inf8_obj.set_value("len", Value::Int(i32::try_from(clen)?))?;
        let inf8 = Value::new_object(&gc8, Reference::Object(inf8_obj));
        let out8 = Value::new_object(&gc8, Reference::from(vec![0i8; 64]));

        assert!(
            inflate_bytes(
                thread8.clone(),
                Parameters::new(vec![
                    inf8.clone(),
                    Value::Long(h8),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                ]),
            )
            .is_err()
        );
        assert_eq!(
            inflate_bytes(
                thread8.clone(),
                Parameters::new(vec![
                    inf8.clone(),
                    Value::Long(h8),
                    out8.clone(),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Int(0))
        );
        // Triggers needDict = true
        assert_eq!(
            inflate_bytes(
                thread8.clone(),
                Parameters::new(vec![
                    inf8.clone(),
                    Value::Long(h8),
                    out8.clone(),
                    Value::Int(0),
                    Value::Int(64),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(inf8.as_object_ref()?.value("needDict")?, Value::from(true));
        end(thread8.clone(), Parameters::new(vec![Value::Long(h8)]))?;
        assert!(
            inflate_bytes(
                thread8,
                Parameters::new(vec![
                    inf8,
                    Value::Long(h8),
                    out8,
                    Value::Int(0),
                    Value::Int(64),
                ]),
            )
            .is_err()
        );

        for ptr in [wrong_addr, dict_addr, raw_addr] {
            vm.native_memory().free(ptr);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_inflate_bytes_bytes_trims_scratch_on_error() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = thread.vm()?.garbage_collector().clone();
        let handle = init(thread.clone(), Parameters::new(vec![Value::Int(0)]))?
            .expect("handle")
            .as_i64()?;

        let oversized_len = MAX_RETAINED_SCRATCH_BYTES * 2;
        let corrupt_input = Value::new_object(&gc, Reference::from(vec![-1i8; oversized_len]));
        let output = Value::new_object(&gc, Reference::from(vec![0i8; 16]));

        let result = inflate_bytes_bytes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(handle),
                corrupt_input,
                Value::Int(0),
                Value::Int(i32::try_from(oversized_len)?),
                output,
                Value::Int(0),
                Value::Int(i32::try_from(oversized_len)?),
            ]),
        );
        assert!(result.is_err());

        INFLATE_SCRATCH.with(|cell| {
            let scratch = cell.borrow();
            assert_eq!(scratch.0, [] as [u8; 0]);
            assert_eq!(scratch.1, [] as [u8; 0]);
            assert!(scratch.0.capacity() <= MAX_RETAINED_SCRATCH_BYTES);
            assert!(scratch.1.capacity() <= MAX_RETAINED_SCRATCH_BYTES);
        });

        end(thread, Parameters::new(vec![Value::Long(handle)]))?;
        Ok(())
    }
}
