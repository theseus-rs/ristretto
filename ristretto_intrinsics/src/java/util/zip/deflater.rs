use crate::bounds;
use flate2::{Compress, Compression, FlushCompress, Status};
use portable_atomic::AtomicI64;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Deflater context containing the compressor and its configuration
struct DeflaterContext {
    compress: Compress,
    level: i32,
    strategy: i32,
    zlib_header: bool, // true = zlib header, false = raw deflate
    finished: bool,
    adler32: u32, // Running Adler32 checksum of input data
}

impl DeflaterContext {
    fn set_dictionary(&mut self, dictionary: &[u8]) -> Result<()> {
        let checksum = self.compress.set_dictionary(dictionary).map_err(|error| {
            ristretto_types::JavaError::IllegalArgumentException(error.to_string())
        })?;
        if self.zlib_header {
            self.adler32 = checksum;
        }
        Ok(())
    }

    fn record_progress(
        &mut self,
        input: &[u8],
        before_in: u64,
        before_out: u64,
    ) -> Result<(usize, usize)> {
        let read = usize::try_from(self.compress.total_in() - before_in)?;
        let written = usize::try_from(self.compress.total_out() - before_out)?;
        if self.zlib_header {
            // The zlib header carries the dictionary checksum. The payload starts a new checksum.
            if before_out == 0 && written != 0 {
                self.adler32 = 1;
            }
            let consumed = bounds::range_to(input, ..read, "Deflater consumed input")?;
            self.adler32 = update_adler32(self.adler32, consumed);
        }
        Ok((read, written))
    }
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
    out_off: usize,
    output_buffer: &[u8],
    bytes_written: usize,
) -> Result<()> {
    let output_end = checked_array_end(out_off, bytes_written, output_bytes.len())?;
    let output = bounds::range_mut(output_bytes, out_off..output_end, "Deflater output")?;
    let source = bounds::range_to(output_buffer, ..bytes_written, "Deflater output buffer")?;
    for (slot, byte) in output.iter_mut().zip(source) {
        *slot = i8::from_ne_bytes(byte.to_ne_bytes());
    }
    Ok(())
}

/// Global storage for Deflater (compression) contexts.
static DEFLATER_HANDLES: RwLock<Option<HashMap<i64, DeflaterContext>>> = RwLock::new(None);
static NEXT_DEFLATER_ID: AtomicI64 = AtomicI64::new(1);

fn get_or_init_deflaters() -> &'static RwLock<Option<HashMap<i64, DeflaterContext>>> {
    let guard = DEFLATER_HANDLES.read();
    if guard.is_none() {
        drop(guard);
        let mut guard = DEFLATER_HANDLES.write();
        if guard.is_none() {
            *guard = Some(HashMap::new());
        }
    }
    &DEFLATER_HANDLES
}

/// Adler-32 modulo constant
const ADLER32_MOD: u32 = 65_521;

/// Update an Adler32 checksum with a slice of bytes
fn update_adler32(adler: u32, data: &[u8]) -> u32 {
    let mut s1 = adler & 0xffff;
    let mut s2 = (adler >> 16) & 0xffff;

    for &byte in data {
        s1 = (s1 + u32::from(byte)) % ADLER32_MOD;
        s2 = (s2 + s1) % ADLER32_MOD;
    }

    (s2 << 16) | s1
}

fn level_to_compression(level: i32) -> Compression {
    match level {
        0 => Compression::none(),
        #[expect(clippy::cast_sign_loss)]
        1..=9 => Compression::new(level as u32),
        _ => Compression::default(), // DEFAULT_COMPRESSION = -1 and any other value
    }
}

#[intrinsic_method(
    "java/util/zip/Deflater.deflateBytes(J[BIII)I",
    LessThanOrEqual(JAVA_8)
)]
#[expect(clippy::match_same_arms)]
#[expect(clippy::too_many_lines)]
pub fn deflate_bytes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flush_mode = parameters.pop_int()?;
    let out_len = parameters.pop_int()?;
    let out_off = parameters.pop_int()?;
    let output_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;
    let deflater = parameters.pop()?;

    let Some(output_ref) = output_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "output array is null".to_string(),
        ))
        .into());
    };

    if out_len <= 0 {
        return Ok(Some(Value::Int(0)));
    }

    #[expect(clippy::cast_sign_loss)]
    let out_off = out_off as usize;
    #[expect(clippy::cast_sign_loss)]
    let out_len = out_len as usize;

    let (input_ref, in_off, in_len, finish, set_params, level) = {
        let deflater = deflater.as_object_ref()?;
        (
            deflater.value("buf")?,
            usize::try_from(deflater.value("off")?.as_i32()?)?,
            usize::try_from(deflater.value("len")?.as_i32()?)?,
            deflater.value("finish")?.as_bool()?,
            deflater.value("setParams")?.as_bool()?,
            deflater.value("level")?.as_i32()?,
        )
    };
    let input_bytes = if input_ref.is_null() || in_len == 0 {
        Vec::new()
    } else {
        let input = input_ref.as_byte_vec_ref()?;
        let input_end = checked_array_end(in_off, in_len, input.len())?;
        bounds::range(&input, in_off..input_end, "Deflater input")?
            .iter()
            .map(|byte| byte.to_ne_bytes()[0])
            .collect::<Vec<_>>()
    };

    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    let Some(map) = guard.as_mut() else {
        return Err(ristretto_types::Error::InternalError(
            "Deflater handles not initialized".to_string(),
        ));
    };
    let Some(context) = map.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Deflater has been closed".to_string(),
        )
        .into());
    };

    if set_params {
        context
            .compress
            .set_level(level_to_compression(level))
            .map_err(|error| {
                ristretto_types::Error::InternalError(format!(
                    "Failed to update compression level: {error}"
                ))
            })?;
        context.level = level;
    }

    let flush = if finish {
        FlushCompress::Finish
    } else {
        match flush_mode {
            0 => FlushCompress::None,
            2 => FlushCompress::Sync,
            3 => FlushCompress::Full,
            _ => FlushCompress::None,
        }
    };

    let mut output_buffer = vec![0u8; out_len];
    let before_in = context.compress.total_in();
    let before_out = context.compress.total_out();
    let status = context
        .compress
        .compress(&input_bytes, &mut output_buffer, flush);

    let status = match status {
        Ok(s) => s,
        Err(error) => {
            return Err(ristretto_types::Error::InternalError(format!(
                "Compression error: {error}"
            )));
        }
    };

    let (bytes_read, bytes_written) =
        context.record_progress(&input_bytes, before_in, before_out)?;

    let finished = matches!(status, Status::StreamEnd);
    if finished {
        context.finished = true;
    }

    // Copy output to array
    if bytes_written > 0 {
        let mut guard = output_ref.as_reference_mut()?;
        let output_bytes = guard.as_byte_vec_mut()?;
        copy_output_bytes(output_bytes, out_off, &output_buffer, bytes_written)?;
    }

    {
        let mut deflater = deflater.as_object_mut()?;
        let next_in_off = in_off.checked_add(bytes_read).ok_or_else(|| {
            ristretto_types::Error::InternalError("Deflater input offset overflow".to_string())
        })?;
        let remaining = in_len.checked_sub(bytes_read).ok_or_else(|| {
            ristretto_types::Error::InternalError(
                "Deflater consumed more bytes than were available".to_string(),
            )
        })?;
        deflater.set_value("off", Value::Int(i32::try_from(next_in_off)?))?;
        deflater.set_value("len", Value::Int(i32::try_from(remaining)?))?;
        deflater.set_value("finished", Value::from(finished))?;
        if set_params {
            deflater.set_value("setParams", Value::from(false))?;
        }
    }

    #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(bytes_written as i32)))
}

#[expect(clippy::match_same_arms)]
fn deflate_core(
    handle: i64,
    input_bytes: &[u8],
    out_len: usize,
    flush_mode: i32,
    params: i32,
) -> Result<(Vec<u8>, usize, i64)> {
    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    let Some(map) = guard.as_mut() else {
        return Err(ristretto_types::Error::InternalError(
            "Deflater handles not initialized".to_string(),
        ));
    };
    let Some(context) = map.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Deflater has been closed".to_string(),
        )
        .into());
    };

    if params & 1 != 0 {
        let level = params >> 3;
        let strategy = (params >> 1) & 3;
        context
            .compress
            .set_level(level_to_compression(level))
            .map_err(|error| {
                ristretto_types::Error::InternalError(format!(
                    "Failed to update compression level: {error}"
                ))
            })?;
        context.level = level;
        context.strategy = strategy;
    }

    let flush = match flush_mode {
        0 => FlushCompress::None,
        2 => FlushCompress::Sync,
        3 => FlushCompress::Full,
        4 => FlushCompress::Finish,
        _ => FlushCompress::None,
    };

    let mut output_buffer = vec![0u8; out_len];
    let before_in = context.compress.total_in();
    let before_out = context.compress.total_out();

    let status = context
        .compress
        .compress(input_bytes, &mut output_buffer, flush)
        .map_err(|error| {
            ristretto_types::Error::InternalError(format!("Compression error: {error}"))
        })?;

    let (bytes_read, bytes_written) =
        context.record_progress(input_bytes, before_in, before_out)?;

    let finished = matches!(status, Status::StreamEnd);
    if finished {
        context.finished = true;
    }

    let mut result = i64::try_from(bytes_read)? | (i64::try_from(bytes_written)? << 31);
    if finished {
        result |= 1i64 << 62;
    }
    Ok((output_buffer, bytes_written, result))
}

fn read_input_array(
    input_ref: Option<ristretto_classloader::GcObject>,
    in_off: usize,
    in_len: usize,
) -> Result<Vec<u8>> {
    let Some(input_ref) = input_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "input array is null".to_string(),
        ))
        .into());
    };
    if in_len == 0 {
        return Ok(Vec::new());
    }
    let guard = input_ref.as_reference()?;
    let bytes = guard.as_byte_vec_ref()?;
    let input_end = checked_array_end(in_off, in_len, bytes.len())?;
    Ok(bounds::range(bytes, in_off..input_end, "Deflater input")?
        .iter()
        .map(|b| {
            #[expect(clippy::cast_sign_loss)]
            let v = *b as u8;
            v
        })
        .collect())
}

#[intrinsic_method(
    "java/util/zip/Deflater.deflateBufferBuffer(JJIJIII)J",
    GreaterThan(JAVA_8)
)]
pub fn deflate_buffer_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let params = parameters.pop_int()?;
    let flush_mode = parameters.pop_int()?;
    let out_len = parameters.pop_int()?;
    let out_addr = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_addr = parameters.pop_long()?;
    let handle = parameters.pop_long()?;

    if out_len <= 0 {
        return Ok(Some(Value::Long(0)));
    }
    #[expect(clippy::cast_sign_loss)]
    let in_len = if in_len > 0 { in_len as usize } else { 0 };
    #[expect(clippy::cast_sign_loss)]
    let out_len = out_len as usize;

    let vm = thread.vm()?;
    let input_bytes = if in_len == 0 {
        Vec::new()
    } else {
        crate::foreign_memory::read_bytes(vm.native_memory(), in_addr, in_len)?
    };
    let (output_buffer, bytes_written, packed) =
        deflate_core(handle, &input_bytes, out_len, flush_mode, params)?;
    if bytes_written > 0 {
        let slice = bounds::range_to(&output_buffer, ..bytes_written, "Deflater direct output")?;
        crate::foreign_memory::write_bytes(vm.native_memory(), out_addr, slice)?;
    }
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method(
    "java/util/zip/Deflater.deflateBufferBytes(JJI[BIIII)J",
    GreaterThan(JAVA_8)
)]
pub fn deflate_buffer_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let params = parameters.pop_int()?;
    let flush_mode = parameters.pop_int()?;
    let out_len = parameters.pop_int()?;
    let out_off = parameters.pop_int()?;
    let output_ref = parameters.pop_reference()?;
    let in_len = parameters.pop_int()?;
    let in_addr = parameters.pop_long()?;
    let handle = parameters.pop_long()?;

    let Some(output_ref) = output_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "output array is null".to_string(),
        ))
        .into());
    };
    if out_len <= 0 {
        return Ok(Some(Value::Long(0)));
    }
    #[expect(clippy::cast_sign_loss)]
    let in_len = if in_len > 0 { in_len as usize } else { 0 };
    #[expect(clippy::cast_sign_loss)]
    let out_off = out_off as usize;
    #[expect(clippy::cast_sign_loss)]
    let out_len = out_len as usize;

    let vm = thread.vm()?;
    let input_bytes = if in_len == 0 {
        Vec::new()
    } else {
        crate::foreign_memory::read_bytes(vm.native_memory(), in_addr, in_len)?
    };
    let (output_buffer, bytes_written, packed) =
        deflate_core(handle, &input_bytes, out_len, flush_mode, params)?;
    if bytes_written > 0 {
        let mut guard = output_ref.as_reference_mut()?;
        let output_bytes = guard.as_byte_vec_mut()?;
        copy_output_bytes(output_bytes, out_off, &output_buffer, bytes_written)?;
    }
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method(
    "java/util/zip/Deflater.deflateBytesBuffer(J[BIIJIII)J",
    GreaterThan(JAVA_8)
)]
pub fn deflate_bytes_buffer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let params = parameters.pop_int()?;
    let flush_mode = parameters.pop_int()?;
    let out_len = parameters.pop_int()?;
    let out_addr = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_off = parameters.pop_int()?;
    let input_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;

    if out_len <= 0 {
        return Ok(Some(Value::Long(0)));
    }
    #[expect(clippy::cast_sign_loss)]
    let in_off = if in_off > 0 { in_off as usize } else { 0 };
    #[expect(clippy::cast_sign_loss)]
    let in_len = if in_len > 0 { in_len as usize } else { 0 };
    #[expect(clippy::cast_sign_loss)]
    let out_len = out_len as usize;

    let input_bytes = read_input_array(input_ref, in_off, in_len)?;
    let (output_buffer, bytes_written, packed) =
        deflate_core(handle, &input_bytes, out_len, flush_mode, params)?;
    if bytes_written > 0 {
        let vm = thread.vm()?;
        let slice = bounds::range_to(&output_buffer, ..bytes_written, "Deflater direct output")?;
        crate::foreign_memory::write_bytes(vm.native_memory(), out_addr, slice)?;
    }
    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method(
    "java/util/zip/Deflater.deflateBytesBytes(J[BII[BIIII)J",
    GreaterThan(JAVA_8)
)]
pub fn deflate_bytes_bytes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let params = parameters.pop_int()?;
    let flush_mode = parameters.pop_int()?;
    let out_len = parameters.pop_int()?;
    let out_off = parameters.pop_int()?;
    let output_ref = parameters.pop_reference()?;
    let in_len = parameters.pop_int()?;
    let in_off = parameters.pop_int()?;
    let input_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;

    let Some(output_ref) = output_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "output array is null".to_string(),
        ))
        .into());
    };
    let input_bytes = read_input_array(
        input_ref,
        if in_off > 0 {
            usize::try_from(in_off)?
        } else {
            0
        },
        if in_len > 0 {
            usize::try_from(in_len)?
        } else {
            0
        },
    )?;

    if out_len <= 0 {
        return Ok(Some(Value::Long(0)));
    }

    #[expect(clippy::cast_sign_loss)]
    let out_off = out_off as usize;
    #[expect(clippy::cast_sign_loss)]
    let out_len = out_len as usize;

    let (output_buffer, bytes_written, packed) =
        deflate_core(handle, &input_bytes, out_len, flush_mode, params)?;

    if bytes_written > 0 {
        let mut guard = output_ref.as_reference_mut()?;
        let output_bytes = guard.as_byte_vec_mut()?;
        copy_output_bytes(output_bytes, out_off, &output_buffer, bytes_written)?;
    }

    Ok(Some(Value::Long(packed)))
}

#[intrinsic_method("java/util/zip/Deflater.end(J)V", Any)]
pub fn end<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    if let Some(map) = guard.as_mut() {
        map.remove(&handle);
    }
    Ok(None)
}

#[intrinsic_method("java/util/zip/Deflater.getAdler(J)I", Any)]
pub fn get_adler<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let deflaters = get_or_init_deflaters();
    let guard = deflaters.read();
    let Some(map) = guard.as_ref() else {
        return Err(ristretto_types::Error::InternalError(
            "Deflater handles not initialized".to_string(),
        ));
    };
    let Some(context) = map.get(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Deflater has been closed".to_string(),
        )
        .into());
    };

    // Return the running Adler32 checksum of all input data
    #[expect(clippy::cast_possible_wrap)]
    Ok(Some(Value::Int(context.adler32 as i32)))
}

/// Initialize a new Deflater.
#[intrinsic_method("java/util/zip/Deflater.init(IIZ)J", Any)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nowrap = parameters.pop_int()? != 0;
    let strategy = parameters.pop_int()?;
    let level = parameters.pop_int()?;

    let compression = level_to_compression(level);
    let zlib_header = !nowrap;
    let compress = Compress::new(compression, zlib_header);

    let context = DeflaterContext {
        compress,
        level,
        strategy,
        zlib_header,
        finished: false,
        adler32: 1, // Initial Adler32 value
    };

    let handle = NEXT_DEFLATER_ID.fetch_add(1, Ordering::SeqCst);
    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    if let Some(map) = guard.as_mut() {
        map.insert(handle, context);
    }

    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("java/util/zip/Deflater.initIDs()V", LessThanOrEqual(JAVA_8))]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("java/util/zip/Deflater.reset(J)V", Any)]
pub fn reset<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;

    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    let Some(map) = guard.as_mut() else {
        return Err(ristretto_types::Error::InternalError(
            "Deflater handles not initialized".to_string(),
        ));
    };
    let Some(context) = map.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Deflater has been closed".to_string(),
        )
        .into());
    };

    // Reset the compressor
    context.compress.reset();
    context.finished = false;
    context.adler32 = 1; // Reset Adler32 to initial value
    Ok(None)
}

#[intrinsic_method("java/util/zip/Deflater.setDictionary(J[BII)V", Any)]
pub fn set_dictionary<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let dict_ref = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;

    let Some(dict_ref) = dict_ref else {
        return Err(ristretto_types::JavaError::NullPointerException(Some(
            "dictionary array is null".to_string(),
        ))
        .into());
    };

    if len <= 0 {
        return Ok(None);
    }

    #[expect(clippy::cast_sign_loss)]
    let off = off as usize;
    #[expect(clippy::cast_sign_loss)]
    let len = len as usize;

    // Get dictionary bytes
    let dict_bytes: Vec<u8> = {
        let guard = dict_ref.as_reference()?;
        let bytes = guard.as_byte_vec_ref()?;
        let end = checked_array_end(off, len, bytes.len())?;
        bounds::range(bytes, off..end, "Deflater dictionary")?
            .iter()
            .map(|b| {
                #[expect(clippy::cast_sign_loss)]
                let v = *b as u8;
                v
            })
            .collect()
    };

    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    let Some(map) = guard.as_mut() else {
        return Err(ristretto_types::Error::InternalError(
            "Deflater handles not initialized".to_string(),
        ));
    };
    let Some(context) = map.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Deflater has been closed".to_string(),
        )
        .into());
    };

    context.set_dictionary(&dict_bytes)?;

    Ok(None)
}

#[intrinsic_method(
    "java/util/zip/Deflater.setDictionaryBuffer(JJI)V",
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

    let deflaters = get_or_init_deflaters();
    let mut guard = deflaters.write();
    let Some(map) = guard.as_mut() else {
        return Err(ristretto_types::Error::InternalError(
            "Deflater handles not initialized".to_string(),
        ));
    };
    let Some(context) = map.get_mut(&handle) else {
        return Err(ristretto_types::JavaError::RuntimeException(
            "Deflater has been closed".to_string(),
        )
        .into());
    };

    context.set_dictionary(&dict_bytes)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{Object, Reference};

    fn create_deflater<T: Thread + 'static>(
        thread: &Arc<T>,
        level: i32,
        nowrap: bool,
    ) -> Result<i64> {
        let mut parameters = Parameters::default();
        parameters.push_int(level); // level
        parameters.push_int(0); // strategy = DEFAULT_STRATEGY
        parameters.push_int(i32::from(nowrap)); // nowrap
        let result = init(thread.clone(), parameters)?;
        Ok(result.expect("handle").as_i64()?)
    }

    #[test]
    fn test_flate2_behavior() {
        // Test that flate2 compresses correctly
        let input = b"Hello World Hello World Hello World";
        let mut compress = Compress::new(Compression::default(), true);
        let mut output = vec![0u8; 200];

        let status = compress
            .compress(input, &mut output, FlushCompress::Finish)
            .unwrap();

        let bytes_read = compress.total_in();
        let bytes_written = compress.total_out();

        assert_eq!(bytes_read, 35, "Should read all input");
        assert!(
            bytes_written > 2,
            "Should write more than just header: {bytes_written}"
        );
        assert!(
            matches!(status, Status::StreamEnd),
            "Should finish: {status:?}"
        );
    }

    #[tokio::test]
    async fn test_init_and_end() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Test init with default compression
        let handle = create_deflater(&thread, -1, false)?;
        assert!(handle > 0);

        // Test end
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        let result = end(thread, parameters)?;
        assert!(result.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_init_nowrap() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Test init with nowrap = true (raw deflate)
        let handle = create_deflater(&thread, 6, true)?;
        assert!(handle > 0);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_get_adler() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, -1, false)?;

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        let result = get_adler(thread.clone(), parameters)?;
        assert_eq!(Some(Value::Int(1)), result);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_reset() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, -1, false)?;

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
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_deflate_bytes_bytes() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, 6, false)?;

        // Create input array
        let input_bytes: Vec<i8> = b"Hello, World!"
            .iter()
            .map(|b| (*b).cast_signed())
            .collect();
        let input_ref = Reference::from(input_bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let input_value = Value::new_object(gc, input_ref);
        let Value::Object(input_wrapped) = input_value else {
            panic!("expected object");
        };

        // Create output array (larger to accommodate compression overhead)
        let output_bytes: Vec<i8> = vec![0i8; 100];
        let output_ref = Reference::from(output_bytes);
        let output_value = Value::new_object(gc, output_ref);
        let Value::Object(output_wrapped) = output_value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_reference(input_wrapped);
        parameters.push_int(0); // in_off
        parameters.push_int(13); // in_len
        parameters.push_reference(output_wrapped);
        parameters.push_int(0); // out_off
        parameters.push_int(100); // out_len
        parameters.push_int(4); // flush = FINISH
        parameters.push_int(0); // params (unused)

        let result = deflate_bytes_bytes(thread.clone(), parameters)?;
        let packed = result.expect("result").as_i64()?;

        // Extract bytes_read from bits 0-30
        let bytes_read = packed & 0x7fff_ffff;
        // Extract bytes_written from bits 31-61
        let bytes_written = (packed >> 31) & 0x7fff_ffff;
        // Check finished flag (bit 62)
        let finished = (packed >> 62) & 1;

        // Should have read all 13 input bytes
        assert_eq!(bytes_read, 13, "Should have read all 13 input bytes");
        // Should have written some output
        assert!(
            bytes_written > 0,
            "Should have written compressed output, got {bytes_written}"
        );
        // Should be finished since we used FINISH flush
        assert_eq!(finished, 1, "Should be finished");

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_deflate_bytes() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;

        let handle = create_deflater(&thread, 6, false)?;
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();

        let input_bytes: Vec<i8> = b"Hello, World!"
            .iter()
            .map(|byte| byte.cast_signed())
            .collect();
        let input_value = Value::new_object(gc, Reference::from(input_bytes));

        let mut deflater_object = Object::new(thread.class("java/util/zip/Deflater").await?)?;
        deflater_object.set_value("buf", input_value)?;
        deflater_object.set_value("off", Value::Int(0))?;
        deflater_object.set_value("len", Value::Int(13))?;
        deflater_object.set_value("level", Value::Int(6))?;
        deflater_object.set_value("finish", Value::from(true))?;
        let deflater = Value::new_object(gc, Reference::Object(deflater_object));

        // Create output array
        let output_bytes: Vec<i8> = vec![0i8; 100];
        let output_ref = Reference::from(output_bytes);
        let output_value = Value::new_object(gc, output_ref);
        let Value::Object(output_wrapped) = output_value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push(deflater.clone());
        parameters.push_long(handle);
        parameters.push_reference(output_wrapped);
        parameters.push_int(0); // out_off
        parameters.push_int(100); // out_len
        parameters.push_int(0); // flush

        let result = deflate_bytes(thread.clone(), parameters)?;
        let bytes_written = result.expect("result").as_i32()?;
        assert!(bytes_written > 0);

        let deflater = deflater.as_object_ref()?;
        assert_eq!(Value::Int(13), deflater.value("off")?);
        assert_eq!(Value::Int(0), deflater.value("len")?);
        assert_eq!(Value::from(true), deflater.value("finished")?);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_set_dictionary() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, 6, false)?;

        // Create dictionary array
        let dict_bytes: Vec<i8> = b"dictionary".iter().map(|b| (*b).cast_signed()).collect();
        let dict_ref = Reference::from(dict_bytes);
        let vm = thread.vm()?;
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

        let result = set_dictionary(thread.clone(), parameters)?;
        assert!(result.is_none());

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_deflate_buffer_buffer_zero_len() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, 6, false)?;

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_long(0); // in_addr
        parameters.push_int(0); // in_len
        parameters.push_long(0); // out_addr
        parameters.push_int(0); // out_len = 0
        parameters.push_int(0); // params
        parameters.push_int(0); // flush

        let result = deflate_buffer_buffer(thread.clone(), parameters)?;
        assert_eq!(Some(Value::Long(0)), result);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_deflate_buffer_bytes_zero_len() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, 6, false)?;

        let output_bytes: Vec<i8> = vec![0i8; 100];
        let output_ref = Reference::from(output_bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let output_value = Value::new_object(gc, output_ref);
        let Value::Object(output_wrapped) = output_value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_long(0); // in_addr
        parameters.push_int(0); // in_len
        parameters.push_reference(output_wrapped);
        parameters.push_int(0); // out_off
        parameters.push_int(0); // out_len = 0
        parameters.push_int(0); // params
        parameters.push_int(0); // flush

        let result = deflate_buffer_bytes(thread.clone(), parameters)?;
        assert_eq!(Some(Value::Long(0)), result);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_deflate_bytes_buffer_zero_len() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, 6, false)?;

        let input_bytes: Vec<i8> = vec![b'a'.cast_signed()];
        let input_ref = Reference::from(input_bytes);
        let vm = thread.vm()?;
        let gc = vm.garbage_collector();
        let input_value = Value::new_object(gc, input_ref);
        let Value::Object(input_wrapped) = input_value else {
            panic!("expected object");
        };

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_reference(input_wrapped);
        parameters.push_int(0); // in_off
        parameters.push_int(1); // in_len
        parameters.push_long(0); // out_addr
        parameters.push_int(0); // out_len = 0
        parameters.push_int(0); // params
        parameters.push_int(0); // flush

        let result = deflate_bytes_buffer(thread.clone(), parameters)?;
        assert_eq!(Some(Value::Long(0)), result);

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_set_dictionary_buffer_zero_len() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let handle = create_deflater(&thread, 6, false)?;

        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        parameters.push_long(0); // addr
        parameters.push_int(0); // len = 0

        let result = set_dictionary_buffer(thread.clone(), parameters)?;
        assert!(result.is_none());

        // Cleanup
        let mut parameters = Parameters::default();
        parameters.push_long(handle);
        end(thread, parameters)?;
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_deflater_all_variants_dictionary_params_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // checked_array_end overflow & OOB
        assert!(checked_array_end(usize::MAX, 1, 10).is_err());
        assert!(checked_array_end(5, 10, 10).is_err());
        assert_eq!(level_to_compression(0), Compression::none());

        // 1. deflateBufferBuffer with real native buffers, dictionary, level change, & all flush modes
        let handle = create_deflater(&thread, 1, false)?;
        let dict = b"shared-dict-bytes";
        let dict_addr = vm.native_memory().allocate(dict.len()).expect("dict");
        vm.native_memory().write_bytes(dict_addr, dict);
        set_dictionary_buffer(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(handle),
                Value::Long(dict_addr),
                Value::Int(i32::try_from(dict.len())?),
            ]),
        )?;
        let dict_adler = get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
            .expect("adler")
            .as_i32()?;
        assert_ne!(dict_adler, 1);

        let payload = b"shared-dict-bytes hello deflate buffer";
        let in_addr = vm.native_memory().allocate(payload.len()).expect("in");
        let out_addr = vm.native_memory().allocate(256).expect("out");
        vm.native_memory().write_bytes(in_addr, payload);

        // params bit 0 set -> updates level (9 << 3 | 1) before buffering, then Sync (2), Full (3), Finish (4)
        for flush_mode in [0, 2, 3, 4] {
            let params_word = if flush_mode == 0 { (9 << 3) | 1 } else { 0 };
            let in_l = if flush_mode == 0 {
                i32::try_from(payload.len())?
            } else {
                0
            };
            let packed = deflate_buffer_buffer(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Long(in_addr),
                    Value::Int(in_l),
                    Value::Long(out_addr),
                    Value::Int(256),
                    Value::Int(flush_mode),
                    Value::Int(params_word),
                ]),
            )?
            .expect("packed")
            .as_i64()?;
            if flush_mode == 4 {
                assert_ne!(packed & (1i64 << 62), 0);
            }
        }

        // 2. deflateBufferBytes & deflateBytesBuffer with real data + null/error paths
        reset(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        let out_arr = Value::new_object(gc, Reference::from(vec![0i8; 256]));
        let Value::Object(out_ref) = out_arr.clone() else {
            panic!("expected obj");
        };
        let packed_bb = deflate_buffer_bytes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(handle),
                Value::Long(in_addr),
                Value::Int(i32::try_from(payload.len())?),
                out_arr.clone(),
                Value::Int(0),
                Value::Int(256),
                Value::Int(4),
                Value::Int(0),
            ]),
        )?
        .expect("bb")
        .as_i64()?;
        assert_ne!(packed_bb & (1i64 << 62), 0);

        // Null output array error
        assert!(
            deflate_buffer_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Long(in_addr),
                    Value::Int(4),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                    Value::Int(4),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );

        reset(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        let in_i8: Vec<i8> = payload.iter().map(|b| b.cast_signed()).collect();
        let in_arr = Value::new_object(gc, Reference::from(in_i8));
        let packed_bytes_to_buf = deflate_bytes_buffer(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(handle),
                in_arr.clone(),
                Value::Int(0),
                Value::Int(i32::try_from(payload.len())?),
                Value::Long(out_addr),
                Value::Int(256),
                Value::Int(4),
                Value::Int(0),
            ]),
        )?
        .expect("byb")
        .as_i64()?;
        assert_ne!(packed_bytes_to_buf & (1i64 << 62), 0);

        // Null input / output errors & zero-len paths
        assert!(
            deflate_bytes_buffer(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Long(out_addr),
                    Value::Int(16),
                    Value::Int(4),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );
        assert!(
            deflate_bytes_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    in_arr.clone(),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                    Value::Int(4),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );
        assert_eq!(
            deflate_bytes_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    in_arr,
                    Value::Int(0),
                    Value::Int(0),
                    out_arr.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Long(0))
        );

        // setDictionary null / zero-len / closed handle errors
        assert!(
            set_dictionary(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(4),
                ]),
            )
            .is_err()
        );
        assert_eq!(
            set_dictionary(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    out_arr.clone(),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );

        // Close handle and verify all operations throw RuntimeException("Deflater has been closed")
        end(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert!(get_adler(thread.clone(), Parameters::new(vec![Value::Long(handle)])).is_err());
        assert!(reset(thread.clone(), Parameters::new(vec![Value::Long(handle)])).is_err());
        assert!(
            set_dictionary(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    out_arr.clone(),
                    Value::Int(0),
                    Value::Int(4),
                ]),
            )
            .is_err()
        );
        assert!(
            set_dictionary_buffer(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Long(dict_addr),
                    Value::Int(4),
                ]),
            )
            .is_err()
        );
        assert!(
            deflate_buffer_buffer(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    Value::Long(in_addr),
                    Value::Int(4),
                    Value::Long(out_addr),
                    Value::Int(16),
                    Value::Int(4),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );

        // Java 8 deflateBytes with setParams=true, finish=false, flush modes 2 & 3, null output, out_len=0, closed handle
        let (_vm8, thread8) = crate::test::java8_thread().await?;
        let gc8 = thread8.vm()?.garbage_collector().clone();
        let h8 = create_deflater(&thread8, 6, false)?;
        let mut d_obj = Object::new(thread8.class("java/util/zip/Deflater").await?)?;
        d_obj.set_value("buf", Value::Object(None))?;
        d_obj.set_value("off", Value::Int(0))?;
        d_obj.set_value("len", Value::Int(0))?;
        d_obj.set_value("level", Value::Int(3))?;
        d_obj.set_value("finish", Value::from(false))?;
        d_obj.set_value("setParams", Value::from(true))?;
        let def8 = Value::new_object(&gc8, Reference::Object(d_obj));
        let out8 = Value::new_object(&gc8, Reference::from(vec![0i8; 64]));
        assert!(
            deflate_bytes(
                thread8.clone(),
                Parameters::new(vec![
                    def8.clone(),
                    Value::Long(h8),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );
        assert_eq!(
            deflate_bytes(
                thread8.clone(),
                Parameters::new(vec![
                    def8.clone(),
                    Value::Long(h8),
                    out8.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Int(0))
        );
        for fm in [2, 3, 99] {
            let _ = deflate_bytes(
                thread8.clone(),
                Parameters::new(vec![
                    def8.clone(),
                    Value::Long(h8),
                    out8.clone(),
                    Value::Int(0),
                    Value::Int(64),
                    Value::Int(fm),
                ]),
            )?;
        }
        end(thread8.clone(), Parameters::new(vec![Value::Long(h8)]))?;
        assert!(
            deflate_bytes(
                thread8,
                Parameters::new(vec![
                    def8,
                    Value::Long(h8),
                    out8,
                    Value::Int(0),
                    Value::Int(64),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );

        let _ = out_ref;
        for ptr in [dict_addr, in_addr, out_addr] {
            vm.native_memory().free(ptr);
        }
        Ok(())
    }
}
