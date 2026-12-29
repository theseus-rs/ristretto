use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaError, JavaObject, Parameters, Result, Thread, VM};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
#[cfg(not(target_family = "wasm"))]
use std::{io::Read, process::Command};
#[cfg(not(target_family = "wasm"))]
use zip::ZipArchive;

const DEFLATE_HINT: &str = "unpack.deflate.hint";
const MAX_PACKED_BYTES: usize = 512 * 1024 * 1024;
const MAX_EXPANDED_BYTES: usize = 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;

#[derive(Debug)]
struct UnpackedEntry {
    name: String,
    data: Vec<u8>,
    modification_time: i32,
    deflated: bool,
}

#[derive(Debug, Default)]
struct UnpackContext {
    entries: VecDeque<UnpackedEntry>,
    options: HashMap<String, String>,
    consumed: i64,
}

#[derive(Debug, Default)]
struct NativeUnpackState {
    contexts: Mutex<HashMap<i64, UnpackContext>>,
}

fn receiver_key(receiver: &Value) -> i64 {
    match receiver {
        Value::Object(Some(reference)) => reference.as_handle_i64(),
        _ => 0,
    }
}

fn state<T: Thread + 'static>(thread: &T) -> Result<Arc<NativeUnpackState>> {
    thread
        .vm()?
        .resource_manager()
        .get_or_init(NativeUnpackState::default)
}

async fn byte_buffer_bytes<T: Thread + 'static>(
    thread: &Arc<T>,
    buffer: &Value,
) -> Result<Vec<u8>> {
    let remaining = thread
        .try_invoke(
            "java/nio/Buffer",
            "remaining()I",
            std::slice::from_ref(buffer),
        )
        .await?
        .as_i32()?;
    let remaining = usize::try_from(remaining)?;
    if remaining > MAX_PACKED_BYTES {
        return Err(JavaError::IoException(format!(
            "Pack200 input exceeds the {MAX_PACKED_BYTES}-byte limit"
        ))
        .into());
    }
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let mut byte_array = Vec::new();
    byte_array.try_reserve_exact(remaining).map_err(|error| {
        ristretto_types::Error::InternalError(format!(
            "Cannot allocate Pack200 input ({remaining} bytes): {error}"
        ))
    })?;
    byte_array.resize(remaining, 0i8);
    let bytes = Value::try_new_object_async(collector, Reference::from(byte_array)).await?;
    thread
        .try_invoke(
            "java/nio/ByteBuffer",
            "get([B)Ljava/nio/ByteBuffer;",
            &[buffer.clone(), bytes.clone()],
        )
        .await?;
    let bytes = bytes.as_byte_vec_ref()?;
    let mut result = Vec::new();
    result.try_reserve_exact(remaining).map_err(|error| {
        ristretto_types::Error::InternalError(format!(
            "Cannot copy Pack200 input ({remaining} bytes): {error}"
        ))
    })?;
    result.extend(bytes.iter().map(|byte| byte.cast_unsigned()));
    Ok(result)
}

async fn input_stream_bytes<T: Thread + 'static>(
    thread: &Arc<T>,
    receiver: &Value,
) -> Result<Vec<u8>> {
    let input = receiver.as_object_ref()?.value("in")?;
    if input.is_null() {
        return Ok(Vec::new());
    }
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let buffer =
        Value::try_new_object_async(collector, Reference::from(vec![0i8; 16 * 1024])).await?;
    let mut result = Vec::new();
    loop {
        let count = thread
            .try_invoke(
                "java/io/InputStream",
                "read([BII)I",
                &[
                    input.clone(),
                    buffer.clone(),
                    Value::Int(0),
                    Value::Int(16 * 1024),
                ],
            )
            .await?
            .as_i32()?;
        if count <= 0 {
            break;
        }
        let count = usize::try_from(count)?;
        let new_length = result
            .len()
            .checked_add(count)
            .ok_or_else(|| JavaError::IoException("Pack200 input size overflow".to_string()))?;
        if new_length > MAX_PACKED_BYTES {
            return Err(JavaError::IoException(format!(
                "Pack200 input exceeds the {MAX_PACKED_BYTES}-byte limit"
            ))
            .into());
        }
        let bytes = buffer.as_byte_vec_ref()?;
        let bytes = bytes.get(..count).ok_or_else(|| {
            JavaError::IoException("Pack200 stream returned an invalid byte count".to_string())
        })?;
        result.try_reserve(count).map_err(|error| {
            ristretto_types::Error::InternalError(format!(
                "Cannot buffer Pack200 input ({new_length} bytes): {error}"
            ))
        })?;
        result.extend(bytes.iter().map(|byte| byte.cast_unsigned()));
    }
    Ok(result)
}

fn unpack200_executable(java_home: &Path) -> std::path::PathBuf {
    let executable = java_home.join("bin").join("unpack200");
    if executable.is_file() {
        return executable;
    }
    executable.with_extension("exe")
}

fn modification_time(date_time: Option<zip::DateTime>) -> i32 {
    let Some(date_time) = date_time else {
        return 0;
    };
    let Ok(date_time) = jiff::civil::DateTime::new(
        i16::try_from(date_time.year()).unwrap_or_default(),
        i8::try_from(date_time.month()).unwrap_or_default(),
        i8::try_from(date_time.day()).unwrap_or_default(),
        i8::try_from(date_time.hour()).unwrap_or_default(),
        i8::try_from(date_time.minute()).unwrap_or_default(),
        i8::try_from(date_time.second()).unwrap_or_default(),
        0,
    ) else {
        return 0;
    };
    date_time
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .ok()
        .and_then(|date_time| i32::try_from(date_time.timestamp().as_second()).ok())
        .unwrap_or_default()
}

#[cfg(not(target_family = "wasm"))]
fn decode_pack200(java_home: &Path, packed: &[u8]) -> Result<VecDeque<UnpackedEntry>> {
    let executable = unpack200_executable(java_home);
    if !executable.is_file() {
        return Err(JavaError::IoException(format!(
            "Pack200 decoder is unavailable at {}",
            executable.display()
        ))
        .into());
    }

    let directory = tempfile::tempdir().map_err(|error| {
        JavaError::IoException(format!(
            "Could not create Pack200 temporary directory: {error}"
        ))
    })?;
    let input_path = directory.path().join("input.pack");
    let output_path = directory.path().join("output.jar");
    std::fs::write(&input_path, packed).map_err(|error| {
        JavaError::IoException(format!("Could not write Pack200 input: {error}"))
    })?;
    let output = Command::new(&executable)
        .arg(&input_path)
        .arg(&output_path)
        .output()
        .map_err(|error| {
            JavaError::IoException(format!("Could not run {}: {error}", executable.display()))
        })?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(
            JavaError::IoException(["Pack200 decoding failed: ", message.trim()].concat()).into(),
        );
    }

    let jar = std::fs::File::open(&output_path).map_err(|error| {
        JavaError::IoException(format!("Could not open decoded Pack200 archive: {error}"))
    })?;
    let mut archive = ZipArchive::new(jar).map_err(|error| {
        JavaError::IoException(format!("Invalid decoded Pack200 archive: {error}"))
    })?;
    if archive.len() > MAX_ENTRIES {
        return Err(JavaError::IoException(format!(
            "Pack200 archive exceeds the {MAX_ENTRIES}-entry limit"
        ))
        .into());
    }

    let mut entries = VecDeque::with_capacity(archive.len());
    let mut expanded_bytes = 0usize;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).map_err(|error| {
            JavaError::IoException(format!("Could not read Pack200 entry {index}: {error}"))
        })?;
        let size = usize::try_from(file.size()).map_err(|_| {
            JavaError::IoException("Pack200 entry is too large for this platform".to_string())
        })?;
        expanded_bytes = expanded_bytes
            .checked_add(size)
            .ok_or_else(|| JavaError::IoException("Pack200 expanded size overflow".to_string()))?;
        if expanded_bytes > MAX_EXPANDED_BYTES {
            return Err(JavaError::IoException(format!(
                "Pack200 output exceeds the {MAX_EXPANDED_BYTES}-byte limit"
            ))
            .into());
        }
        let mut data = Vec::new();
        data.try_reserve_exact(size).map_err(|error| {
            ristretto_types::Error::InternalError(format!(
                "Could not allocate Pack200 entry ({size} bytes): {error}"
            ))
        })?;
        file.read_to_end(&mut data).map_err(|error| {
            JavaError::IoException(format!("Could not extract Pack200 entry {index}: {error}"))
        })?;
        let modification_time = modification_time(file.last_modified());
        entries.push_back(UnpackedEntry {
            name: file
                .name()
                .map_err(|error| {
                    JavaError::IoException(format!(
                        "Could not read Pack200 entry {index} name: {error}"
                    ))
                })?
                .into_owned(),
            data,
            modification_time,
            deflated: file.compression() == zip::CompressionMethod::Deflated,
        });
    }
    Ok(entries)
}

#[cfg(target_family = "wasm")]
fn decode_pack200(_java_home: &Path, _packed: &[u8]) -> Result<VecDeque<UnpackedEntry>> {
    Err(JavaError::IoException("Pack200 decoding is unavailable on WebAssembly".to_string()).into())
}

async fn wrap_byte_buffer<T: Thread + 'static>(thread: &Arc<T>, data: Vec<u8>) -> Result<Value> {
    let vm = thread.vm()?;
    let collector = vm.garbage_collector();
    let length = data.len();
    let mut signed_data = Vec::new();
    signed_data.try_reserve_exact(length).map_err(|error| {
        ristretto_types::Error::InternalError(format!(
            "Cannot allocate Pack200 Java byte buffer ({length} bytes): {error}"
        ))
    })?;
    signed_data.extend(data.into_iter().map(u8::cast_signed));
    let array = Value::try_new_object_async(collector, Reference::from(signed_data)).await?;
    thread
        .try_invoke(
            "java/nio/ByteBuffer",
            "wrap([B)Ljava/nio/ByteBuffer;",
            &[array],
        )
        .await
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.finish()J",
    LessThanOrEqual(JAVA_11)
)]
pub fn finish<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop().unwrap_or_else(|_| Value::null());
    let key = receiver_key(&receiver);
    let consumed = state(thread.as_ref())?
        .contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key)
        .map_or(0, |context| context.consumed);
    if !receiver.is_null() {
        receiver
            .as_object_mut()?
            .set_value("unpackerPtr", Value::Long(0))?;
    }
    Ok(Some(Value::Long(consumed)))
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.getNextFile([Ljava/lang/Object;)Z",
    LessThanOrEqual(JAVA_11)
)]
pub async fn get_next_file<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parts = parameters.pop()?;
    let receiver = parameters.pop().unwrap_or_else(|_| Value::null());
    let entry = state(thread.as_ref())?
        .contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(&receiver_key(&receiver))
        .and_then(|context| {
            let mut entry = context.entries.pop_front()?;
            match context.options.get(DEFLATE_HINT).map(String::as_str) {
                Some("true") => entry.deflated = true,
                Some("false") => entry.deflated = false,
                _ => {}
            }
            Some(entry)
        });
    let Some(entry) = entry else {
        return Ok(Some(Value::from(false)));
    };

    let size = u64::try_from(entry.data.len())?;
    let name = entry.name.to_object(&thread).await?;
    let data = wrap_byte_buffer(&thread, entry.data).await?;
    let int_parts = {
        let (_class, values) = parts.as_class_vec_ref()?;
        let Some(first) = values.first().cloned() else {
            return Err(JavaError::ArrayIndexOutOfBoundsException {
                index: 0,
                length: 0,
            }
            .into());
        };
        first
    };
    {
        let mut values = int_parts.as_int_vec_mut()?;
        let values_length = values.len();
        let [size_high, size_low, modification_time, deflated, ..] = &mut *values else {
            return Err(JavaError::ArrayIndexOutOfBoundsException {
                index: 3,
                length: values_length,
            }
            .into());
        };
        *size_high = i32::try_from(size >> 32)?;
        *size_low = u32::try_from(size & u64::from(u32::MAX))?.cast_signed();
        *modification_time = entry.modification_time;
        *deflated = i32::from(entry.deflated);
    }
    {
        let (_class, mut values) = parts.as_class_vec_mut()?;
        let values_length = values.len();
        let [_, name_slot, data_slot, trailing_data_slot, ..] = &mut *values else {
            return Err(JavaError::ArrayIndexOutOfBoundsException {
                index: 3,
                length: values_length,
            }
            .into());
        };
        *name_slot = name;
        *data_slot = data;
        *trailing_data_slot = Value::Object(None);
    }
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.getOption(Ljava/lang/String;)Ljava/lang/String;",
    LessThanOrEqual(JAVA_11)
)]
pub async fn get_option<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let property = parameters.pop()?;
    let receiver = parameters.pop().unwrap_or_else(|_| Value::null());
    if property.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let property = property.as_string()?;
    let value = state(thread.as_ref())?
        .contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&receiver_key(&receiver))
        .and_then(|context| context.options.get(&property).cloned());
    match value {
        Some(value) => Ok(Some(value.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.getUnusedInput()Ljava/nio/ByteBuffer;",
    LessThanOrEqual(JAVA_11)
)]
pub fn get_unused_input<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // The runtime decoder consumes the complete supplied Pack200 stream in one operation.
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.initIDs()V",
    LessThanOrEqual(JAVA_11)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.setOption(Ljava/lang/String;Ljava/lang/String;)Z",
    LessThanOrEqual(JAVA_11)
)]
pub fn set_option<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let property = parameters.pop()?;
    let receiver = parameters.pop().unwrap_or_else(|_| Value::null());
    if property.is_null() || value.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let property = property.as_string()?;
    let value = value.as_string()?;
    let supported = if property == DEFLATE_HINT {
        matches!(value.as_str(), "true" | "false" | "keep")
    } else {
        property.starts_with("com.sun.java.util.jar.pack.")
    };
    if !supported {
        return Ok(Some(Value::from(false)));
    }
    state(thread.as_ref())?
        .contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(receiver_key(&receiver))
        .or_default()
        .options
        .insert(property, value);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "com/sun/java/util/jar/pack/NativeUnpack.start(Ljava/nio/ByteBuffer;J)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn start<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let offset = usize::try_from(parameters.pop_long()?)?;
    let buffer = parameters.pop()?;
    let receiver = parameters.pop().unwrap_or_else(|_| Value::null());
    let mut packed = if buffer.is_null() {
        input_stream_bytes(&thread, &receiver).await?
    } else {
        byte_buffer_bytes(&thread, &buffer).await?
    };
    if offset > packed.len() {
        return Err(JavaError::IllegalArgumentException(format!(
            "Pack200 offset {offset} exceeds input length {}",
            packed.len()
        ))
        .into());
    }
    if offset != 0 {
        packed.drain(..offset);
    }
    if packed.is_empty() {
        return Err(JavaError::IoException("Empty Pack200 input".to_string()).into());
    }

    let java_home = thread.vm()?.java_home().clone();
    let packed_length = packed.len();
    #[cfg(not(target_family = "wasm"))]
    let entries = {
        tokio::task::spawn_blocking(move || decode_pack200(&java_home, &packed))
            .await
            .map_err(|error| {
                ristretto_types::Error::InternalError(format!(
                    "Pack200 decoder task failed: {error}"
                ))
            })??
    };
    #[cfg(target_family = "wasm")]
    let entries = decode_pack200(&java_home, &packed)?;
    let file_count = u32::try_from(entries.len())?;
    let key = receiver_key(&receiver);
    let unpack_state = state(thread.as_ref())?;
    let mut contexts = unpack_state
        .contexts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let options = contexts
        .remove(&key)
        .map_or_else(HashMap::new, |context| context.options);
    contexts.insert(
        key,
        UnpackContext {
            entries,
            options,
            consumed: i64::try_from(packed_length)?,
        },
    );
    drop(contexts);
    if !receiver.is_null() {
        receiver
            .as_object_mut()?
            .set_value("unpackerPtr", Value::Long(if key == 0 { 1 } else { key }))?;
    }
    Ok(Some(Value::Long(i64::from(file_count))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn options_round_trip() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let property = "com.sun.java.util.jar.pack.verbose"
            .to_object(&thread)
            .await?;
        let value = "2".to_object(&thread).await?;
        let result = set_option(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), property.clone(), value.clone()]),
        )?;
        assert_eq!(Some(Value::from(true)), result);
        let result = get_option(thread, Parameters::new(vec![Value::Object(None), property]))
            .await?
            .expect("option");
        assert_eq!("2", result.as_string()?);
        Ok(())
    }

    #[tokio::test]
    async fn preset_input_reads_only_the_remaining_slice() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;
        for allocator in ["allocate", "allocateDirect"] {
            let buffer = thread
                .try_invoke(
                    "java/nio/ByteBuffer",
                    &format!("{allocator}(I)Ljava/nio/ByteBuffer;"),
                    &[Value::Int(5)],
                )
                .await?;
            let bytes = Value::try_new_object_async(
                vm.garbage_collector(),
                Reference::from(vec![12i8, -54, -2, -48, 13]),
            )
            .await?;
            thread
                .try_invoke(
                    "java/nio/ByteBuffer",
                    "put([B)Ljava/nio/ByteBuffer;",
                    &[buffer.clone(), bytes],
                )
                .await?;
            thread
                .try_invoke(
                    "java/nio/ByteBuffer",
                    "limit(I)Ljava/nio/ByteBuffer;",
                    &[buffer.clone(), Value::Int(4)],
                )
                .await?;
            thread
                .try_invoke(
                    "java/nio/ByteBuffer",
                    "position(I)Ljava/nio/ByteBuffer;",
                    &[buffer.clone(), Value::Int(1)],
                )
                .await?;
            assert_eq!(
                byte_buffer_bytes(&thread, &buffer).await?,
                [0xca, 0xfe, 0xd0]
            );
            assert_eq!(byte_buffer_bytes(&thread, &buffer).await?, Vec::<u8>::new());
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn runtime_unpack200_decodes_archive() -> Result<()> {
        use std::io::Write;
        let (vm, _) = crate::test::java11_thread().await?;
        let java_home = vm.java_home();
        let packer_executable = ristretto_test_util::jdk::tool_path(java_home, "pack200");
        if !unpack200_executable(java_home).is_file() || !packer_executable.is_file() {
            return Ok(());
        }
        let directory = tempfile::tempdir()?;
        let jar_path = directory.path().join("input.jar");
        let pack_path = directory.path().join("input.pack");
        {
            let file = std::fs::File::create(&jar_path)?;
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("hello.txt", zip::write::SimpleFileOptions::default())
                .map_err(|error| ristretto_types::Error::InternalError(error.to_string()))?;
            writer.write_all(b"hello Pack200")?;
            writer
                .finish()
                .map_err(|error| ristretto_types::Error::InternalError(error.to_string()))?;
        }
        let output = Command::new(packer_executable)
            .arg("--no-gzip")
            .arg(&pack_path)
            .arg(&jar_path)
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let packed = std::fs::read(pack_path)?;
        let entries = decode_pack200(java_home, &packed)?;
        let entry = entries
            .into_iter()
            .find(|entry| entry.name == "hello.txt")
            .expect("hello entry");
        assert_eq!(b"hello Pack200", entry.data.as_slice());
        let thread = vm
            .thread_handles()
            .get(&1)
            .await
            .expect("primordial thread")
            .thread
            .clone();
        verify_native_unpack_inputs(&thread, &packed).await?;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    async fn buffered_pack_stream<T: Thread + 'static>(
        thread: &Arc<T>,
        packed: &[u8],
    ) -> Result<Value> {
        let bytes = Value::new_object(
            thread.vm()?.garbage_collector(),
            Reference::from(
                packed
                    .iter()
                    .copied()
                    .map(u8::cast_signed)
                    .collect::<Vec<_>>(),
            ),
        );
        let stream = thread
            .object("java/io/ByteArrayInputStream", "[B", &[bytes])
            .await?;
        thread
            .object(
                "java/io/BufferedInputStream",
                "Ljava/io/InputStream;",
                &[stream],
            )
            .await
    }

    #[cfg(not(target_family = "wasm"))]
    async fn verify_native_unpack_inputs<T: Thread + 'static>(
        thread: &Arc<T>,
        packed: &[u8],
    ) -> Result<()> {
        let vm = thread.vm()?;
        let collector = vm.garbage_collector();
        let unpacker = thread
            .object(
                "com/sun/java/util/jar/pack/UnpackerImpl",
                "",
                &[] as &[Value],
            )
            .await?;
        let receiver = thread
            .object(
                "com/sun/java/util/jar/pack/NativeUnpack",
                "Lcom/sun/java/util/jar/pack/UnpackerImpl;",
                &[unpacker],
            )
            .await?;
        let options = Parameters::new(vec![
            receiver.clone(),
            DEFLATE_HINT.to_object(thread).await?,
            "false".to_object(thread).await?,
        ]);
        assert_eq!(
            set_option(thread.clone(), options)?,
            Some(Value::from(true))
        );
        for from_stream in [false, true] {
            let (input, offset) = if from_stream {
                let buffered = buffered_pack_stream(thread, packed).await?;
                receiver.as_object_mut()?.set_value("in", buffered)?;
                (Value::Object(None), 0)
            } else {
                let mut prefixed = b"prefix".to_vec();
                prefixed.extend_from_slice(packed);
                (wrap_byte_buffer(thread, prefixed).await?, 6)
            };
            let file_count = start(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), input, Value::Long(offset)]),
            )
            .await?;
            assert_eq!(file_count, Some(Value::Long(1)));
            let metadata = Value::new_object(collector, Reference::from(vec![0i32; 4]));
            let slots = Value::new_object(
                collector,
                Reference::try_from((
                    thread.class("[Ljava/lang/Object;").await?,
                    vec![
                        metadata.clone(),
                        Value::Object(None),
                        Value::Object(None),
                        Value::Object(None),
                    ],
                ))?,
            );
            let args = || Parameters::new(vec![receiver.clone(), slots.clone()]);
            assert_eq!(
                get_next_file(thread.clone(), args()).await?,
                Some(Value::from(true))
            );
            let (_, fields) = slots.as_class_vec_ref()?;
            let [_, name, data, trailing] = fields.as_slice() else {
                panic!("expected four entry slots")
            };
            assert_eq!(name.as_string()?, "hello.txt");
            assert!(trailing.is_null());
            assert_eq!(byte_buffer_bytes(thread, data).await?, b"hello Pack200");
            assert_eq!(
                metadata.as_int_vec_ref()?.get(..2),
                Some([0, i32::try_from(b"hello Pack200".len())?].as_slice())
            );
            if !from_stream {
                assert_eq!(metadata.as_int_vec_ref()?.get(3), Some(&0));
            }
            assert_eq!(
                get_next_file(thread.clone(), args()).await?,
                Some(Value::from(false))
            );
            assert_eq!(
                finish(thread.clone(), Parameters::new(vec![receiver.clone()]))?,
                Some(Value::Long(i64::try_from(packed.len())?))
            );
            assert_eq!(
                receiver.as_object_ref()?.value("unpackerPtr")?,
                Value::Long(0)
            );
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_native_unpack_options_entries_and_errors() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await?;

        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_unused_input(thread.clone(), Parameters::default())?,
            Some(Value::Object(None))
        );

        // modification_time helper
        assert_eq!(modification_time(None), 0);
        let dt = zip::DateTime::from_date_and_time(2024, 6, 15, 12, 30, 0).expect("dt");
        assert_ne!(modification_time(Some(dt)), 0);

        // setOption & getOption edge cases
        let bad_prop = "unknown.prop".to_object(&thread).await?;
        let hint_prop = DEFLATE_HINT.to_object(&thread).await?;
        let val_true = "true".to_object(&thread).await?;
        let val_bad = "maybe".to_object(&thread).await?;
        assert_eq!(
            set_option(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    val_true.clone(),
                ]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            set_option(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), bad_prop, val_true.clone()]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            set_option(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), hint_prop.clone(), val_bad]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            set_option(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), hint_prop.clone(), val_true]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            get_option(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await?,
            Some(Value::Object(None))
        );
        let missing = "com.sun.java.util.jar.pack.missing"
            .to_object(&thread)
            .await?;
        assert_eq!(
            get_option(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), missing]),
            )
            .await?,
            Some(Value::Object(None))
        );

        // Manually inject UnpackContext entries to exercise get_next_file, deflate hint, & finish
        {
            let st = state(thread.as_ref())?;
            let mut map = st
                .contexts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ctx = map.entry(0).or_default();
            ctx.consumed = 99;
            ctx.entries.push_back(UnpackedEntry {
                name: "a.class".to_string(),
                data: b"classdata".to_vec(),
                modification_time: 1234,
                deflated: false,
            });
            ctx.entries.push_back(UnpackedEntry {
                name: "b.txt".to_string(),
                data: b"text".to_vec(),
                modification_time: 5678,
                deflated: true,
            });
        }

        let gc = vm.garbage_collector();
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;

        // Error: empty parts array
        let empty_slots = Value::try_new_object_async(
            gc,
            Reference::try_from((obj_arr_cls.clone(), Vec::<Value>::new()))?,
        )
        .await?;
        assert!(
            get_next_file(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), empty_slots]),
            )
            .await
            .is_err()
        );

        // Re-insert since previous popped entry before failing on empty slots
        {
            let st = state(thread.as_ref())?;
            let mut map = st
                .contexts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ctx = map.entry(0).or_default();
            ctx.entries.push_front(UnpackedEntry {
                name: "a.class".to_string(),
                data: b"classdata".to_vec(),
                modification_time: 1234,
                deflated: false,
            });
        }

        // Error: short int[]
        let short_meta = Value::try_new_object_async(gc, Reference::from(vec![0i32; 2])).await?;
        let short_meta_slots = Value::try_new_object_async(
            gc,
            Reference::try_from((
                obj_arr_cls.clone(),
                vec![
                    short_meta,
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            ))?,
        )
        .await?;
        assert!(
            get_next_file(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), short_meta_slots]),
            )
            .await
            .is_err()
        );

        // Valid get_next_file with DEFLATE_HINT = "true"
        let meta = Value::try_new_object_async(gc, Reference::from(vec![0i32; 4])).await?;
        let slots = Value::try_new_object_async(
            gc,
            Reference::try_from((
                obj_arr_cls,
                vec![
                    meta.clone(),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ],
            ))?,
        )
        .await?;
        assert_eq!(
            get_next_file(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), slots.clone()]),
            )
            .await?,
            Some(Value::from(true))
        );
        assert_eq!(meta.as_int_vec_ref()?.get(3), Some(&1));
        assert_eq!(
            get_next_file(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), slots]),
            )
            .await?,
            Some(Value::from(false))
        );
        assert_eq!(
            finish(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Long(99))
        );

        // start error paths: offset > len and empty input
        let small_buf = wrap_byte_buffer(&thread, vec![1, 2]).await?;
        assert!(
            start(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), small_buf, Value::Long(5)]),
            )
            .await
            .is_err()
        );
        let empty_buf = wrap_byte_buffer(&thread, Vec::new()).await?;
        assert!(
            start(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), empty_buf, Value::Long(0)]),
            )
            .await
            .is_err()
        );

        // decode_pack200 missing executable path
        let fake_home = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        assert!(decode_pack200(fake_home.path(), b"fake").is_err());

        // stream_bytes with receiver.in == null
        let unpacker = thread
            .object(
                "com/sun/java/util/jar/pack/UnpackerImpl",
                "",
                &[] as &[Value],
            )
            .await?;
        let null_in_receiver = thread
            .object(
                "com/sun/java/util/jar/pack/NativeUnpack",
                "Lcom/sun/java/util/jar/pack/UnpackerImpl;",
                &[unpacker],
            )
            .await?;
        assert_eq!(
            input_stream_bytes(&thread, &null_in_receiver).await?,
            Vec::<u8>::new()
        );

        // get_next_file with 3-element parts array where parts[0] is valid int[4]
        {
            let st = state(thread.as_ref())?;
            let mut map = st
                .contexts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ctx = map.entry(0).or_default();
            ctx.entries.push_front(UnpackedEntry {
                name: "short.class".to_string(),
                data: b"x".to_vec(),
                modification_time: 0,
                deflated: false,
            });
        }
        let ok_meta = Value::try_new_object_async(gc, Reference::from(vec![0i32; 4])).await?;
        let three_slots = Value::try_new_object_async(
            gc,
            Reference::try_from((
                thread.class("[Ljava/lang/Object;").await?,
                vec![ok_meta, Value::Object(None), Value::Object(None)],
            ))?,
        )
        .await?;
        assert!(
            get_next_file(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), three_slots]),
            )
            .await
            .is_err()
        );

        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::PermissionsExt;

            let bin_dir = fake_home.path().join("bin");
            std::fs::create_dir_all(&bin_dir)?;
            let script = bin_dir.join("unpack200");

            // Non-executable -> Command::output error
            std::fs::write(&script, "#!/bin/sh\nexit 0\n")?;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644))?;
            assert!(decode_pack200(fake_home.path(), b"fake").is_err());

            // Failing exit code -> status failure error
            std::fs::write(&script, "#!/bin/sh\necho bad pack >&2\nexit 1\n")?;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
            assert!(decode_pack200(fake_home.path(), b"fake").is_err());

            // Succeeds without creating output jar -> File::open error
            std::fs::write(&script, "#!/bin/sh\nexit 0\n")?;
            assert!(decode_pack200(fake_home.path(), b"fake").is_err());

            // Writes invalid zip -> ZipArchive::new error
            std::fs::write(&script, "#!/bin/sh\nprintf 'not-a-zip' > \"$2\"\nexit 0\n")?;
            assert!(decode_pack200(fake_home.path(), b"fake").is_err());

            // Writes a valid zip with 1 entry -> decodes entry cleanly
            let sample_jar = fake_home.path().join("sample.jar");
            {
                let file = std::fs::File::create(&sample_jar)?;
                let mut writer = zip::ZipWriter::new(file);
                writer
                    .start_file("ok.txt", zip::write::SimpleFileOptions::default())
                    .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
                writer.write_all(b"ok")?;
                writer
                    .finish()
                    .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
            }
            std::fs::write(
                &script,
                format!("#!/bin/sh\ncp '{}' \"$2\"\nexit 0\n", sample_jar.display()),
            )?;
            let decoded = decode_pack200(fake_home.path(), b"fake")?;
            assert_eq!(decoded.len(), 1);
        }

        // Invalid zip::DateTime (Feb 30) triggers modification_time fallback (line 176)
        if let Ok(bad_dt) = zip::DateTime::try_from_msdos((2 << 5) | 0x1E, 0) {
            assert_eq!(modification_time(Some(bad_dt)), 0);
        }
        Ok(())
    }
}
