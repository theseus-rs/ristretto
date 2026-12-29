use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nAvailable(JZ)I", Any)]
pub fn n_available<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?; // boolean as int
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        let buf = handle
            .buffer
            .lock()
            .map_err(|_| ristretto_types::Error::InternalError("buffer lock poisoned".into()))?;
        let available = if handle.is_source {
            // For source (output): how many bytes can be written
            handle.buffer_size_bytes.saturating_sub(buf.len())
        } else {
            // For target (input): how many bytes can be read
            buf.len()
        };
        return Ok(Some(Value::Int(
            i32::try_from(available).unwrap_or(i32::MAX),
        )));
    }
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nClose(JZ)V", Any)]
pub fn n_close<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let vm = thread.vm()?;
    let audio = vm
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let mut guard = handles.write();
    if let Some(handle) = guard.remove(&handle_id) {
        handle.close_signal.store(true, Ordering::Relaxed);
        if let Some(bridge) = vm.display_backend().and_then(|b| b.audio_bridge()) {
            bridge.close_stream(handle_id);
        }
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        if let Some(ctx) = handle.audio_context {
            let _ = ctx.inner().close();
        }
    }
    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nFlush(JZ)V", Any)]
pub fn n_flush<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        let mut buf = handle
            .buffer
            .lock()
            .map_err(|_| ristretto_types::Error::InternalError("buffer lock poisoned".into()))?;
        buf.clear();
    }
    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nGetBufferSize(JZ)I", Any)]
#[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
pub fn n_get_buffer_size<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        return Ok(Some(Value::Int(handle.buffer_size_bytes as i32)));
    }
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nGetBytePosition(JZJ)J", Any)]
pub fn n_get_byte_position<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _java_pos = parameters.pop_long()?;
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        let pos = handle.byte_position.load(Ordering::Relaxed);
        return Ok(Some(Value::Long(pos)));
    }
    Ok(Some(Value::Long(0)))
}

#[intrinsic_method(
    "com/sun/media/sound/DirectAudioDevice.nGetFormats(IIZLjava/util/Vector;)V",
    Any
)]
pub async fn n_get_formats<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let vector = parameters.pop()?;
    let _is_source = parameters.pop_int()?;
    let _device_id = parameters.pop_int()?;
    let _mixer_index = parameters.pop_int()?;

    // Standard PCM formats: sample rates, bit depths, channels
    let sample_rates: &[f32] = &[8000.0, 11025.0, 16000.0, 22050.0, 44100.0, 48000.0];
    let bit_depths: &[i32] = &[8, 16];
    let channels_list: &[i32] = &[1, 2];

    let vector_class = thread.class("java/util/Vector").await?;
    let add_method = vector_class.resolve_method("addElement", "(Ljava/lang/Object;)V")?;

    let receiver_class = vector.as_object_ref()?.class().clone();
    let add_method = receiver_class.select_concrete_method(&add_method)?;

    for &sample_rate in sample_rates {
        for &bits in bit_depths {
            for &channels in channels_list {
                // AudioFormat(float sampleRate, int sampleSizeInBits, int channels,
                //             boolean signed, boolean bigEndian)
                let format = thread
                    .object(
                        "javax/sound/sampled/AudioFormat",
                        "FIIZZ",
                        &[
                            Value::Float(sample_rate),
                            Value::Int(bits),
                            Value::Int(channels),
                            Value::Int(1), // signed = true
                            Value::Int(0), // bigEndian = false
                        ],
                    )
                    .await?;

                thread
                    .execute(
                        &add_method.declaring_class,
                        &add_method.method,
                        &[vector.clone(), format],
                    )
                    .await?;
            }
        }
    }

    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nIsStillDraining(JZ)Z", Any)]
pub fn n_is_still_draining<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let vm = thread.vm()?;
    let audio = vm
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        #[cfg(not(target_family = "wasm"))]
        if !handle.device_available {
            return Ok(Some(Value::from(false)));
        }
        #[cfg(all(target_family = "wasm", not(target_os = "unknown")))]
        if vm
            .display_backend()
            .and_then(|b| b.audio_bridge())
            .is_none()
        {
            return Ok(Some(Value::from(false)));
        }
        let buf = handle
            .buffer
            .lock()
            .map_err(|_| ristretto_types::Error::InternalError("buffer lock poisoned".into()))?;
        let draining = handle.is_running.load(Ordering::Relaxed) && !buf.is_empty();
        return Ok(Some(Value::from(draining)));
    }
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nOpen(IIZIFIIIZZI)J", Any)]
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn n_open<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buffer_size = parameters.pop_int()?;
    let _is_big_endian = parameters.pop_int()?; // boolean
    let _is_signed = parameters.pop_int()?; // boolean
    let channels = parameters.pop_int()?;
    let _frame_size = parameters.pop_int()?;
    let sample_size_in_bits = parameters.pop_int()?;
    let sample_rate = parameters.pop_float()?;
    let _encoding = parameters.pop_int()?;
    let is_source = parameters.pop_int()?; // boolean
    let _device_id = parameters.pop_int()?;
    let _mixer_index = parameters.pop_int()?;

    let frame_size = (sample_size_in_bits / 8 * channels) as u32;
    let buffer_size_bytes = if buffer_size > 0 {
        buffer_size as usize
    } else {
        (sample_rate as usize) * (frame_size as usize) / 2 // ~0.5 second buffer
    };

    #[cfg(not(target_family = "wasm"))]
    {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let buffer: Arc<Mutex<VecDeque<u8>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(buffer_size_bytes)));
        let byte_position = Arc::new(portable_atomic::AtomicI64::new(0));
        let is_running = Arc::new(AtomicBool::new(false));
        let close_signal = Arc::new(AtomicBool::new(false));

        let vm = thread.vm()?;
        let audio = vm
            .resource_manager()
            .get_or_init(super::audio_state::AudioState::new)?;
        let handle_id = audio.next_audio_id();
        let has_bridge = vm
            .display_backend()
            .and_then(|b| b.audio_bridge())
            .is_some();
        let mut audio_handle = super::audio_state::AudioStreamHandle {
            buffer,
            sample_rate: sample_rate as u32,
            channels: channels as u16,
            sample_size_bits: sample_size_in_bits as u32,
            frame_size,
            byte_position,
            is_source: is_source != 0,
            is_running,
            buffer_size_bytes,
            close_signal,
            device_available: has_bridge,
        };

        if !has_bridge {
            audio_handle.device_available = start_native_audio_stream(&audio_handle);
        }

        let handles = audio.audio_handles();
        let mut guard = handles.write();
        guard.insert(handle_id, audio_handle);

        Ok(Some(Value::Long(handle_id)))
    }

    #[cfg(target_family = "wasm")]
    {
        use portable_atomic::AtomicI64;
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let sample_rate_u32 = sample_rate as u32;

        // Create Web Audio AudioContext
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        let audio_context = {
            let opts = web_sys::AudioContextOptions::new();
            opts.set_sample_rate(sample_rate);
            web_sys::AudioContext::new_with_context_options(&opts)
                .ok()
                .map(super::audio_state::WasmValue::new)
        };

        let audio = thread
            .vm()?
            .resource_manager()
            .get_or_init(super::audio_state::AudioState::new)?;
        let handle_id = audio.next_audio_id();

        let buffer: Arc<Mutex<VecDeque<u8>>> =
            Arc::new(Mutex::new(VecDeque::with_capacity(buffer_size_bytes)));

        let audio_handle = super::audio_state::AudioStreamHandle {
            buffer,
            sample_rate: sample_rate_u32,
            channels: channels as u16,
            sample_size_bits: sample_size_in_bits as u32,
            frame_size,
            byte_position: Arc::new(AtomicI64::new(0)),
            is_source: is_source != 0,
            is_running: Arc::new(AtomicBool::new(false)),
            buffer_size_bytes,
            close_signal: Arc::new(AtomicBool::new(false)),
            #[cfg(all(target_family = "wasm", target_os = "unknown"))]
            audio_context,
            #[cfg(all(target_family = "wasm", target_os = "unknown"))]
            schedule_time: 0.0,
        };

        let handles = audio.audio_handles();
        let mut guard = handles.write();
        guard.insert(handle_id, audio_handle);

        Ok(Some(Value::Long(handle_id)))
    }
}

/// Starts a native stream and waits until device initialization finishes.
/// Returns `true` if a native audio stream was successfully opened and started.
#[cfg(not(target_family = "wasm"))]
#[expect(clippy::too_many_lines)]
fn start_native_audio_stream(handle: &super::audio_state::AudioStreamHandle) -> bool {
    let buf_clone = Arc::clone(&handle.buffer);
    let pos_clone = Arc::clone(&handle.byte_position);
    let running_clone = Arc::clone(&handle.is_running);
    let close_clone = Arc::clone(&handle.close_signal);
    let bits_per_sample = handle.sample_size_bits;
    let is_source_bool = handle.is_source;
    let channels_u16 = handle.channels;
    let sample_rate_u32 = handle.sample_rate;
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        let host = cpal::default_host();
        let device = if is_source_bool {
            host.default_output_device()
        } else {
            host.default_input_device()
        };

        let Some(device) = device else {
            let _ = tx.send(false);
            return;
        };

        let default_config = device.default_output_config().ok();
        let supported_config = device
            .supported_output_configs()
            .ok()
            .and_then(|mut configs| {
                configs.find(|c| {
                    c.channels() >= channels_u16
                        && c.min_sample_rate() <= sample_rate_u32
                        && c.max_sample_rate() >= sample_rate_u32
                })
            });

        let (actual_channels, actual_sample_rate) = if let Some(sc) = &supported_config {
            (
                sc.channels(),
                sample_rate_u32.clamp(sc.min_sample_rate(), sc.max_sample_rate()),
            )
        } else if let Some(dc) = &default_config {
            (dc.channels(), dc.sample_rate())
        } else {
            (channels_u16, sample_rate_u32)
        };

        let config = cpal::StreamConfig {
            channels: actual_channels,
            sample_rate: actual_sample_rate,
            buffer_size: cpal::BufferSize::Default,
        };

        let source_channels = channels_u16;
        let mut resampler =
            LinearResampler::new(source_channels, sample_rate_u32, actual_sample_rate);
        let stream = if is_source_bool {
            device.build_output_stream(
                config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    if actual_sample_rate == sample_rate_u32 || sample_rate_u32 == 0 {
                        write_output_samples(
                            data,
                            &buf_clone,
                            &pos_clone,
                            &running_clone,
                            bits_per_sample,
                            source_channels,
                            actual_channels,
                        );
                    } else {
                        resampler.write_resampled_output_samples(
                            data,
                            &buf_clone,
                            &pos_clone,
                            &running_clone,
                            bits_per_sample,
                            actual_channels,
                        );
                    }
                },
                |err| {
                    tracing::error!("Audio output stream error: {err}");
                },
                None,
            )
        } else {
            device.build_input_stream(
                config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    read_input_samples(data, &buf_clone, &pos_clone, &running_clone);
                },
                |err| {
                    tracing::error!("Audio input stream error: {err}");
                },
                None,
            )
        };

        let Ok(stream) = stream else {
            let _ = tx.send(false);
            return;
        };

        let _ = stream.play();
        let _ = tx.send(true);

        while !close_clone.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        drop(stream);
    });

    // Even if the audio device failed, create the handle so Java can proceed.
    // Audio data will simply be discarded if no device is available.
    rx.recv().unwrap_or(false)
}

/// Stateful linear resampler used when the host audio output device runs at a different sample
/// rate than the Java `AudioFormat` (for example, 48 kHz Bluetooth output for a 44.1 kHz stream).
#[cfg(not(target_family = "wasm"))]
struct LinearResampler {
    source_channels: u16,
    step: f64,
    frac: f64,
    primed: bool,
    prev_frame: Vec<f32>,
    curr_frame: Vec<f32>,
}

#[cfg(not(target_family = "wasm"))]
impl LinearResampler {
    fn new(source_channels: u16, source_rate: u32, actual_rate: u32) -> Self {
        let ch = usize::from(source_channels.max(1));
        let step = if actual_rate > 0 {
            f64::from(source_rate) / f64::from(actual_rate)
        } else {
            1.0
        };
        Self {
            source_channels: source_channels.max(1),
            step,
            frac: 0.0,
            primed: false,
            prev_frame: vec![0.0; ch],
            curr_frame: vec![0.0; ch],
        }
    }

    #[expect(clippy::cast_possible_truncation)]
    fn write_resampled_output_samples(
        &mut self,
        data: &mut [f32],
        buffer: &std::sync::Mutex<std::collections::VecDeque<u8>>,
        byte_position: &portable_atomic::AtomicI64,
        is_running: &std::sync::atomic::AtomicBool,
        bits_per_sample: u32,
        actual_channels: u16,
    ) {
        if !is_running.load(Ordering::Relaxed) {
            data.fill(0.0);
            return;
        }
        let Ok(mut buffer) = buffer.lock() else {
            data.fill(0.0);
            return;
        };
        let bytes_per_frame =
            usize::from(self.source_channels) * if bits_per_sample == 16 { 2 } else { 1 };
        let mut bytes_consumed = 0i64;
        if !self.primed && buffer.len() >= bytes_per_frame {
            for sample in &mut self.prev_frame {
                *sample = decode_sample(&mut buffer, bits_per_sample, &mut bytes_consumed);
            }
            if buffer.len() >= bytes_per_frame {
                for sample in &mut self.curr_frame {
                    *sample = decode_sample(&mut buffer, bits_per_sample, &mut bytes_consumed);
                }
            } else {
                self.curr_frame.copy_from_slice(&self.prev_frame);
            }
            self.primed = true;
        }
        for frame in data.chunks_mut(usize::from(actual_channels)) {
            #[expect(clippy::cast_sign_loss)]
            let advance = if self.frac >= 1.0 {
                let n = self.frac.trunc() as usize;
                self.frac -= self.frac.trunc();
                n
            } else {
                0
            };
            for _ in 0..advance {
                self.prev_frame.copy_from_slice(&self.curr_frame);
                if buffer.len() >= bytes_per_frame {
                    for sample in &mut self.curr_frame {
                        *sample = decode_sample(&mut buffer, bits_per_sample, &mut bytes_consumed);
                    }
                } else {
                    self.curr_frame.fill(0.0);
                }
            }
            let alpha = self.frac as f32;
            if self.source_channels == 1 {
                let p = self.prev_frame.first().copied().unwrap_or(0.0);
                let c = self.curr_frame.first().copied().unwrap_or(0.0);
                frame.fill((c - p).mul_add(alpha, p));
            } else {
                for (ch_idx, out) in frame.iter_mut().enumerate() {
                    if let (Some(&p), Some(&c)) =
                        (self.prev_frame.get(ch_idx), self.curr_frame.get(ch_idx))
                    {
                        *out = (c - p).mul_add(alpha, p);
                    } else {
                        *out = 0.0;
                    }
                }
            }
            self.frac += self.step;
        }
        byte_position.fetch_add(bytes_consumed, Ordering::Relaxed);
    }
}

/// Decodes one complete PCM sample, leaving incomplete samples buffered.
#[cfg(not(target_family = "wasm"))]
fn decode_sample(
    buffer: &mut std::collections::VecDeque<u8>,
    bits_per_sample: u32,
    bytes_consumed: &mut i64,
) -> f32 {
    if bits_per_sample == 16 {
        if buffer.len() < 2 {
            return 0.0;
        }
        let low = buffer.pop_front().unwrap_or(0);
        let high = buffer.pop_front().unwrap_or(0);
        *bytes_consumed += 2;
        return f32::from(i16::from_le_bytes([low, high])) / 32768.0;
    }
    let Some(byte) = buffer.pop_front() else {
        return 0.0;
    };
    *bytes_consumed += 1;
    (f32::from(byte) - 128.0) / 128.0
}

/// Fills output frames and advances the position by the number of consumed bytes.
#[cfg(not(target_family = "wasm"))]
fn write_output_samples(
    data: &mut [f32],
    buffer: &std::sync::Mutex<std::collections::VecDeque<u8>>,
    byte_position: &portable_atomic::AtomicI64,
    is_running: &std::sync::atomic::AtomicBool,
    bits_per_sample: u32,
    source_channels: u16,
    actual_channels: u16,
) {
    if !is_running.load(Ordering::Relaxed) {
        data.fill(0.0);
        return;
    }
    let Ok(mut buffer) = buffer.lock() else {
        data.fill(0.0);
        return;
    };
    let mut bytes_consumed = 0;
    for frame in data.chunks_mut(usize::from(actual_channels)) {
        let sample = decode_sample(&mut buffer, bits_per_sample, &mut bytes_consumed);
        if source_channels == 1 {
            // Mono source: duplicate to all output channels.
            frame.fill(sample);
            continue;
        }
        if let Some(first_channel) = frame.first_mut() {
            *first_channel = sample;
        }
        for channel in frame
            .iter_mut()
            .skip(1)
            .take(usize::from(source_channels - 1))
        {
            *channel = decode_sample(&mut buffer, bits_per_sample, &mut bytes_consumed);
        }
        for channel in frame.iter_mut().skip(usize::from(source_channels)) {
            *channel = 0.0;
        }
    }
    byte_position.fetch_add(bytes_consumed, Ordering::Relaxed);
}

/// Buffers captured samples and advances the input byte position.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
fn read_input_samples(
    data: &[f32],
    buffer: &std::sync::Mutex<std::collections::VecDeque<u8>>,
    byte_position: &portable_atomic::AtomicI64,
    is_running: &std::sync::atomic::AtomicBool,
) {
    if !is_running.load(Ordering::Relaxed) {
        return;
    }
    let Ok(mut buffer) = buffer.lock() else {
        return;
    };
    for &sample in data {
        let byte = f32::mul_add(sample, 128.0, 128.0).clamp(0.0, 255.0) as u8;
        buffer.push_back(byte);
    }
    byte_position.fetch_add(data.len() as i64, Ordering::Relaxed);
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nRead(J[BIII)I", Any)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
pub fn n_read<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _conversion_size = parameters.pop_int()?;
    let len = parameters.pop_int()?;
    let _offset = parameters.pop_int()?;
    let _data = parameters.pop()?; // byte array
    let handle_id = parameters.pop_long()?;

    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        let mut buf = handle
            .buffer
            .lock()
            .map_err(|_| ristretto_types::Error::InternalError("buffer lock poisoned".into()))?;
        let available = buf.len().min(len as usize);
        let _bytes: Vec<u8> = buf.drain(..available).collect();
        return Ok(Some(Value::Int(available as i32)));
    }
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nRequiresServicing(JZ)Z", Any)]
pub fn n_requires_servicing<T: ristretto_types::Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nService(JZ)V", Any)]
pub fn n_service<T: ristretto_types::Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nSetBytePosition(JZJ)V", Any)]
pub fn n_set_byte_position<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_pos = parameters.pop_long()?;
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        handle.byte_position.store(new_pos, Ordering::Relaxed);
    }
    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nStart(JZ)V", Any)]
pub fn n_start<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        handle.is_running.store(true, Ordering::Relaxed);
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        if let Some(ctx) = &handle.audio_context {
            let _ = ctx.inner().resume();
        }
    }
    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nStop(JZ)V", Any)]
pub fn n_stop<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_source = parameters.pop_int()?;
    let handle_id = parameters.pop_long()?;
    let audio = thread
        .vm()?
        .resource_manager()
        .get_or_init(super::audio_state::AudioState::new)?;
    let handles = audio.audio_handles();
    let guard = handles.read();
    if let Some(handle) = guard.get(&handle_id) {
        handle.is_running.store(false, Ordering::Relaxed);
        #[cfg(all(target_family = "wasm", target_os = "unknown"))]
        if let Some(ctx) = &handle.audio_context {
            let _ = ctx.inner().suspend();
        }
    }
    Ok(None)
}

#[intrinsic_method("com/sun/media/sound/DirectAudioDevice.nWrite(J[BIIIFF)I", Any)]
pub fn n_write<T: ristretto_types::Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _right = parameters.pop_float()?;
    let _left = parameters.pop_float()?;
    let _conversion_size = parameters.pop_int()?;
    let len = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let data = parameters.pop()?; // byte array
    let handle_id = parameters.pop_long()?;

    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        let vm = thread.vm()?;
        let audio = vm
            .resource_manager()
            .get_or_init(super::audio_state::AudioState::new)?;
        let handles = audio.audio_handles();
        let guard = handles.read();
        if let Some(handle) = guard.get(&handle_id)
            && let Ok(bytes) = data.as_bytes()
        {
            let (Ok(start), Ok(length)) = (usize::try_from(offset), usize::try_from(len)) else {
                return Ok(Some(Value::Int(0)));
            };
            if let Some(end) = start.checked_add(length)
                && end <= bytes.len()
                && let Some(pcm_bytes) = bytes.get(start..end)
            {
                if let Some(bridge) = vm.display_backend().and_then(|b| b.audio_bridge()) {
                    let samples = decode_pcm_to_f32(pcm_bytes, handle.sample_size_bits);
                    if !samples.is_empty() {
                        bridge.write_pcm(handle_id, handle.sample_rate, handle.channels, &samples);
                    }
                    handle.byte_position.fetch_add(
                        i64::try_from(pcm_bytes.len()).unwrap_or(0),
                        Ordering::Relaxed,
                    );
                    return Ok(Some(Value::Int(len)));
                }
                #[cfg(all(target_family = "wasm", not(target_os = "unknown")))]
                {
                    // No host audio bridge is attached on headless WASI; discard PCM bytes without
                    // filling an undrained buffer that would wedge `SourceDataLine.write()`.
                    handle.byte_position.fetch_add(
                        i64::try_from(pcm_bytes.len()).unwrap_or(0),
                        Ordering::Relaxed,
                    );
                    return Ok(Some(Value::Int(len)));
                }
                #[cfg(not(target_family = "wasm"))]
                {
                    if !handle.device_available {
                        // No native audio device is attached (e.g. headless CI); discard PCM bytes
                        // without blocking Java's SourceDataLine.write() loop.
                        handle.byte_position.fetch_add(
                            i64::try_from(pcm_bytes.len()).unwrap_or(0),
                            Ordering::Relaxed,
                        );
                        return Ok(Some(Value::Int(len)));
                    }
                    let mut buf = handle.buffer.lock().map_err(|_| {
                        ristretto_types::Error::InternalError("buffer lock poisoned".into())
                    })?;
                    // Limit how much we write to available buffer space to create
                    // backpressure, matching JDK native nWrite behavior.
                    let available = handle.buffer_size_bytes.saturating_sub(buf.len());
                    let to_write = available.min(end - start);
                    let actual_end = start + to_write;
                    if let Some(bytes_to_write) = bytes.get(start..actual_end) {
                        for &byte in bytes_to_write {
                            buf.push_back(byte);
                        }
                        return Ok(Some(Value::Int(i32::try_from(to_write)?)));
                    }
                }
            }
        }
        Ok(Some(Value::Int(0)))
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        let audio = thread
            .vm()?
            .resource_manager()
            .get_or_init(super::audio_state::AudioState::new)?;
        let written = wasm_write_audio(&audio, handle_id, &data, offset, len);
        Ok(Some(Value::Int(written)))
    }
}

/// Converts raw little-endian PCM bytes into interleaved `[-1.0, 1.0]` `f32` samples.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[expect(clippy::cast_precision_loss)]
fn decode_pcm_to_f32(pcm_bytes: &[u8], sample_size_bits: u32) -> Vec<f32> {
    match sample_size_bits {
        8 => pcm_bytes
            .iter()
            .map(|&b| (f32::from(b) - 128.0) / 128.0)
            .collect(),
        24 => pcm_bytes
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[b0, b1, b2]| {
                let s = i32::from_le_bytes([0, b0, b1, b2]) >> 8;
                s as f32 / 8_388_608.0
            })
            .collect(),
        _ => pcm_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[b0, b1]| f32::from(i16::from_le_bytes([b0, b1])) / 32768.0)
            .collect(),
    }
}

/// Convert PCM bytes to float samples and schedule via Web Audio API.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
fn wasm_write_audio(
    audio: &super::audio_state::AudioState,
    handle_id: i64,
    data: &Value,
    offset: i32,
    len: i32,
) -> i32 {
    let Ok(bytes) = data.as_bytes() else {
        return 0;
    };
    let start = offset as usize;
    let end = (offset + len) as usize;
    let Some(pcm_bytes) = bytes.get(start..end) else {
        return 0;
    };

    // Get audio format info and audio context from the handle
    let (sample_rate, channels, sample_size_bits) = {
        let handles = audio.audio_handles();
        let guard = handles.read();
        let Some(handle) = guard.get(&handle_id) else {
            return 0;
        };
        handle
            .byte_position
            .fetch_add(pcm_bytes.len() as i64, Ordering::Relaxed);
        (handle.sample_rate, handle.channels, handle.sample_size_bits)
    };

    let handles = audio.audio_handles();
    let mut guard = handles.write();
    let Some(handle) = guard.get_mut(&handle_id) else {
        return 0;
    };
    let Some(ctx_wrapper) = &handle.audio_context else {
        return len;
    };
    let ctx = ctx_wrapper.inner();

    let num_frames = match sample_size_bits {
        8 => pcm_bytes.len() / channels as usize,
        24 => pcm_bytes.len() / (3 * channels as usize),
        _ => pcm_bytes.len() / (2 * channels as usize),
    };

    if num_frames == 0 {
        return len;
    }

    let Ok(audio_buffer) = ctx.create_buffer(
        u32::from(channels),
        num_frames as u32,
        f32::from(sample_rate as u16),
    ) else {
        return len;
    };

    // Convert PCM bytes to float samples per channel
    for ch in 0..channels as usize {
        let mut samples = vec![0.0f32; num_frames];
        for (i, sample) in samples.iter_mut().enumerate() {
            *sample = match sample_size_bits {
                8 => {
                    let idx = i * channels as usize + ch;
                    let Some(&byte) = pcm_bytes.get(idx) else {
                        continue;
                    };
                    (f32::from(byte) - 128.0) / 128.0
                }
                16 => {
                    let idx = (i * channels as usize + ch) * 2;
                    let Some(bytes) = pcm_bytes.get(idx..idx + 2) else {
                        continue;
                    };
                    let Ok([first, second]) = <[u8; 2]>::try_from(bytes) else {
                        continue;
                    };
                    let sample = i16::from_le_bytes([first, second]);
                    f32::from(sample) / 32768.0
                }
                24 => {
                    let idx = (i * channels as usize + ch) * 3;
                    let Some(bytes) = pcm_bytes.get(idx..idx + 3) else {
                        continue;
                    };
                    let Ok([first, second, third]) = <[u8; 3]>::try_from(bytes) else {
                        continue;
                    };
                    let sample = i32::from_le_bytes([0, first, second, third]);
                    sample as f32 / 8_388_608.0
                }
                _ => 0.0,
            };
        }
        let _ = audio_buffer.copy_to_channel(&samples, ch as i32);
    }

    let Ok(source) = ctx.create_buffer_source() else {
        return len;
    };
    source.set_buffer(Some(&audio_buffer));
    let _ = source.connect_with_audio_node(&ctx.destination());

    // Schedule for gapless playback
    let current_time = ctx.current_time();
    let start_at = if handle.schedule_time > current_time {
        handle.schedule_time
    } else {
        current_time
    };
    let _ = source.start_with_when(start_at);
    let duration = num_frames as f64 / f64::from(sample_rate as u16);
    handle.schedule_time = start_at + duration;

    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_output_sample_decoding_and_channels() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let cases = [
            (vec![0, 128, 0, 64], 16, 2, 2, vec![-1.0, 0.5], 4),
            (vec![0, 128, 0, 64], 16, 1, 2, vec![-1.0, -1.0, 0.5, 0.5], 4),
            (vec![0, 192], 8, 2, 3, vec![-1.0, 0.5, 0.0], 2),
            (vec![0, 128, 42], 16, 2, 2, vec![-1.0, 0.0], 2),
            (vec![], 16, 1, 2, vec![0.0, 0.0], 0),
            (vec![192], 8, 1, 2, vec![0.5, 0.5, 0.0, 0.0], 1),
        ];
        for (bytes, bits, source_channels, actual_channels, expected, consumed) in cases {
            let remaining: VecDeque<_> = bytes.iter().skip(consumed).copied().collect();
            let buffer = Mutex::new(VecDeque::from(bytes));
            let position = portable_atomic::AtomicI64::new(7);
            let mut output = vec![42.0; expected.len()];
            write_output_samples(
                &mut output,
                &buffer,
                &position,
                &AtomicBool::new(true),
                bits,
                source_channels,
                actual_channels,
            );
            assert_eq!(output, expected);
            assert_eq!(
                position.load(Ordering::Relaxed),
                7 + i64::try_from(consumed).unwrap()
            );
            assert_eq!(*buffer.lock().unwrap(), remaining);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_paused_audio_preserves_buffer_and_position() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let buffer = Mutex::new(VecDeque::from([192]));
        let position = portable_atomic::AtomicI64::new(7);
        let running = AtomicBool::new(false);
        let mut output = [42.0; 2];
        write_output_samples(&mut output, &buffer, &position, &running, 8, 1, 2);
        read_input_samples(&[0.5], &buffer, &position, &running);
        assert_eq!(output, [0.0; 2]);
        assert_eq!(*buffer.lock().unwrap(), VecDeque::from([192]));
        assert_eq!(position.load(Ordering::Relaxed), 7);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_input_samples_clamp_and_advance_position() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let buffer = Mutex::new(VecDeque::new());
        let position = portable_atomic::AtomicI64::new(7);
        read_input_samples(
            &[-2.0, -1.0, 0.0, 0.5, 1.0, 2.0],
            &buffer,
            &position,
            &AtomicBool::new(true),
        );
        assert_eq!(
            *buffer.lock().unwrap(),
            VecDeque::from([0, 0, 128, 192, 255, 255])
        );
        assert_eq!(position.load(Ordering::Relaxed), 13);
    }

    #[tokio::test]
    async fn direct_audio_formats_have_consistent_pcm_frame_sizes() -> Result<()> {
        use std::collections::BTreeSet;

        let (_vm, thread) = crate::test::thread().await?;
        let vector = thread
            .object("java/util/Vector", "", &[] as &[Value])
            .await?;
        let params = Parameters::new(vec![
            Value::Int(0),
            Value::Int(0),
            Value::Int(1),
            vector.clone(),
        ]);
        n_get_formats(thread, params).await?;
        let object = vector.as_object_ref()?;
        let count = usize::try_from(object.value("elementCount")?.as_i32()?)?;
        let (_, elements) = object.value("elementData")?.as_class_vec_ref()?;
        let mut actual = BTreeSet::new();
        assert!(count <= elements.len());
        for format in elements.iter().take(count) {
            let format = format.as_object_ref()?;
            let rate = format.value("sampleRate")?.as_f32()?.to_bits();
            let bits = format.value("sampleSizeInBits")?.as_i32()?;
            let channels = format.value("channels")?.as_i32()?;
            assert_eq!(format.value("frameSize")?.as_i32()?, bits / 8 * channels);
            assert_eq!(format.value("frameRate")?.as_f32()?.to_bits(), rate);
            assert_eq!(format.value("bigEndian")?.as_i32()?, 0);
            assert!(actual.insert((rate, bits, channels)));
        }
        assert_eq!(count, 24);
        for rate in [8000.0f32, 11025.0, 16000.0, 22050.0, 44100.0, 48000.0] {
            for bits in [8, 16] {
                for channels in [1, 2] {
                    assert!(actual.contains(&(rate.to_bits(), bits, channels)));
                }
            }
        }
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn playback_write_and_flush_respect_the_queue_capacity() -> Result<()> {
        use crate::com::sun::media::sound::audio_state::{AudioState, AudioStreamHandle};
        use ristretto_classloader::Reference;
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let (vm, thread) = crate::test::thread().await?;
        let audio = vm.resource_manager().get_or_init(AudioState::new)?;
        let id = audio.next_audio_id();
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        let closed = Arc::new(AtomicBool::new(false));
        audio.audio_handles().write().insert(
            id,
            AudioStreamHandle {
                buffer: buffer.clone(),
                sample_rate: 8000,
                channels: 1,
                sample_size_bits: 8,
                frame_size: 1,
                byte_position: Arc::default(),
                is_source: true,
                is_running: Arc::default(),
                buffer_size_bytes: 3,
                close_signal: closed.clone(),
                device_available: true,
            },
        );
        let params = || Parameters::new(vec![Value::Long(id), Value::Int(1)]);
        let data = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![1i8, 2, 3, -1, 5]),
        )
        .await?;
        let write = || {
            Parameters::new(vec![
                Value::Long(id),
                data.clone(),
                Value::Int(1),
                Value::Int(4),
                Value::Int(0),
                Value::Float(1.0),
                Value::Float(1.0),
            ])
        };
        assert_eq!(
            n_get_buffer_size(thread.clone(), params())?,
            Some(Value::Int(3))
        );
        assert_eq!(n_write(thread.clone(), write())?, Some(Value::Int(3)));
        assert_eq!(*buffer.lock().unwrap(), VecDeque::from([2, 3, 255]));
        assert_eq!(n_available(thread.clone(), params())?, Some(Value::Int(0)));
        assert_eq!(n_write(thread.clone(), write())?, Some(Value::Int(0)));
        assert_eq!(
            n_is_still_draining(thread.clone(), params())?,
            Some(Value::from(false))
        );
        n_start(thread.clone(), params())?;
        assert_eq!(
            n_is_still_draining(thread.clone(), params())?,
            Some(Value::from(true))
        );
        n_stop(thread.clone(), params())?;
        assert_eq!(
            n_is_still_draining(thread.clone(), params())?,
            Some(Value::from(false))
        );
        n_flush(thread.clone(), params())?;
        assert!(buffer.lock().unwrap().is_empty());
        assert_eq!(n_available(thread.clone(), params())?, Some(Value::Int(3)));
        n_close(thread, params())?;
        assert!(closed.load(Ordering::Relaxed));
        assert!(!audio.audio_handles().read().contains_key(&id));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_linear_resampler_upsamples_without_overflow() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        // 4 mono 16-bit samples: 0, 16384 (0.5), 32767 (~1.0), 16384 (0.5)
        let mut raw = Vec::new();
        for s in [0i16, 16_384, 32_767, 16_384] {
            raw.extend_from_slice(&s.to_le_bytes());
        }
        let buffer = Mutex::new(VecDeque::from(raw));
        let position = portable_atomic::AtomicI64::new(0);
        let running = AtomicBool::new(true);
        let mut resampler = LinearResampler::new(1, 24_000, 48_000);
        let mut out = vec![0.0f32; 8]; // 4 stereo frames at 2x rate
        resampler.write_resampled_output_samples(&mut out, &buffer, &position, &running, 16, 2);
        assert!((out.first().copied().unwrap_or(f32::NAN) - 0.0).abs() < 1e-4);
        assert!((out.get(1).copied().unwrap_or(f32::NAN) - 0.0).abs() < 1e-4);
        assert!((out.get(2).copied().unwrap_or(f32::NAN) - 0.25).abs() < 1e-3);
        assert!((out.get(3).copied().unwrap_or(f32::NAN) - 0.25).abs() < 1e-3);
        assert!((out.get(4).copied().unwrap_or(f32::NAN) - 0.5).abs() < 1e-3);
        assert!(position.load(Ordering::Relaxed) >= 4);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn headless_no_device_discards_writes_without_blocking() -> Result<()> {
        use crate::com::sun::media::sound::audio_state::{AudioState, AudioStreamHandle};
        use ristretto_classloader::Reference;
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let (vm, thread) = crate::test::thread().await?;
        let audio = vm.resource_manager().get_or_init(AudioState::new)?;
        let id = audio.next_audio_id();
        let buffer = Arc::new(Mutex::new(VecDeque::new()));
        audio.audio_handles().write().insert(
            id,
            AudioStreamHandle {
                buffer: buffer.clone(),
                sample_rate: 44_100,
                channels: 2,
                sample_size_bits: 16,
                frame_size: 4,
                byte_position: Arc::default(),
                is_source: true,
                is_running: Arc::new(AtomicBool::new(true)),
                buffer_size_bytes: 4,
                close_signal: Arc::default(),
                device_available: false,
            },
        );
        let data = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![1i8, 2, 3, 4, 5, 6, 7, 8]),
        )
        .await?;
        let write_params = Parameters::new(vec![
            Value::Long(id),
            data,
            Value::Int(0),
            Value::Int(8),
            Value::Int(0),
            Value::Float(1.0),
            Value::Float(1.0),
        ]);
        assert_eq!(n_write(thread.clone(), write_params)?, Some(Value::Int(8)));
        assert!(buffer.lock().unwrap().is_empty());
        assert_eq!(
            n_is_still_draining(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Int(1)])
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            n_get_byte_position(
                thread,
                Parameters::new(vec![Value::Long(id), Value::Int(1), Value::Long(0)])
            )?,
            Some(Value::Long(8))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_n_available() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1)); // is_source
        let result = n_available(thread, params)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_close() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        let result = n_close(thread, params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_n_flush() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        let result = n_flush(thread, params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_n_get_buffer_size() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        let result = n_get_buffer_size(thread, params)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_get_byte_position() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        params.push(Value::Long(0));
        let result = n_get_byte_position(thread, params)?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_get_formats() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_get_formats(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_n_is_still_draining() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        let result = n_is_still_draining(thread, params)?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_requires_servicing() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_requires_servicing(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_service() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = n_service(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_n_set_byte_position() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        params.push(Value::Long(0));
        let result = n_set_byte_position(thread, params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_n_start() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        let result = n_start(thread, params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_n_stop() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Int(1));
        let result = n_stop(thread, params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_n_read() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Object(None)); // byte array
        params.push(Value::Int(0)); // offset
        params.push(Value::Int(0)); // len
        params.push(Value::Int(0)); // conversion_size
        let result = n_read(thread, params)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_n_write() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push(Value::Long(0));
        params.push(Value::Object(None)); // byte array
        params.push(Value::Int(0)); // offset
        params.push(Value::Int(0)); // len
        params.push(Value::Int(0)); // conversion_size
        params.push(Value::Float(1.0)); // left
        params.push(Value::Float(1.0)); // right
        let result = n_write(thread, params)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_decode_pcm_and_resampler_variants() {
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        // decode_pcm_to_f32 for 8-bit, 16-bit, 24-bit
        let f8 = decode_pcm_to_f32(&[0, 128, 255], 8);
        assert_eq!(f8.len(), 3);
        assert!((f8.first().copied().unwrap_or_default() - (-1.0)).abs() < 1e-4);
        assert!((f8.get(1).copied().unwrap_or_default() - 0.0).abs() < 1e-4);

        let f16 = decode_pcm_to_f32(&[0, 128, 0, 64], 16);
        assert_eq!(f16, vec![-1.0, 0.5]);

        let f24 = decode_pcm_to_f32(&[0, 0, 64, 0, 0, 128], 24);
        assert_eq!(f24.len(), 2);
        assert!((f24.first().copied().unwrap_or_default() - 0.5).abs() < 1e-4);
        assert!((f24.get(1).copied().unwrap_or_default() - (-1.0)).abs() < 1e-4);

        // LinearResampler stereo, 8-bit, actual_rate == 0, paused, extra channels, underrun
        let mut r0 = LinearResampler::new(2, 48_000, 0);
        let paused = AtomicBool::new(false);
        let running = AtomicBool::new(true);
        let pos = portable_atomic::AtomicI64::new(0);
        let buf = Mutex::new(VecDeque::from(vec![128u8, 255, 64, 192, 128, 128]));
        let mut out = vec![1.0f32; 9];
        r0.write_resampled_output_samples(&mut out, &buf, &pos, &paused, 8, 3);
        assert_eq!(out, vec![0.0; 9]);

        // Stereo source into 3-channel output (actual_channels > source_channels) and underrun
        let mut r_stereo = LinearResampler::new(2, 48_000, 24_000);
        r_stereo.write_resampled_output_samples(&mut out, &buf, &pos, &running, 8, 3);
        assert_eq!(out.get(2).copied(), Some(0.0));
        assert!(pos.load(Ordering::Relaxed) >= 4);

        // Single-frame prime branch (buffer has only 1 frame)
        let buf_one = Mutex::new(VecDeque::from(vec![192u8]));
        let mut r_one = LinearResampler::new(1, 24_000, 48_000);
        let mut out_one = vec![0.0f32; 4];
        r_one.write_resampled_output_samples(&mut out_one, &buf_one, &pos, &running, 8, 1);
        assert!((out_one.first().copied().unwrap_or_default() - 0.5).abs() < 1e-4);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_direct_audio_bridge_open_write_read_position_close() -> Result<()> {
        use crate::com::sun::media::sound::audio_state::AudioState;
        use ristretto_classfile::VerifyMode;
        use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION, Reference};
        use ristretto_gc::GarbageCollector;
        use ristretto_types::{
            AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
            FileDialogRequest, HeadlessDisplayBackend, Modifiers, Rect, ScreenInfo, SelectedFile,
            WindowConfig, WindowGeometry, WindowId, WindowState,
        };
        use ristretto_vm::{ConfigurationBuilder, VM as ConcreteVm};
        use std::any::Any;
        use std::path::PathBuf;
        use std::sync::atomic::AtomicUsize;

        #[derive(Debug, Default)]
        struct MockAudioBridge {
            samples_written: AtomicUsize,
            closed: AtomicUsize,
        }
        #[expect(clippy::renamed_function_params)]
        impl AudioBridge for MockAudioBridge {
            fn write_pcm(&self, _id: i64, _rate: u32, _ch: u16, samples: &[f32]) {
                self.samples_written
                    .fetch_add(samples.len(), Ordering::Relaxed);
            }
            fn close_stream(&self, _id: i64) {
                self.closed.fetch_add(1, Ordering::Relaxed);
            }
            fn send_midi(&self, _msg: &[u8]) {}
        }

        #[derive(Debug)]
        struct AudioBackend(Arc<MockAudioBridge>);
        #[expect(clippy::renamed_function_params)]
        impl DisplayBackend for AudioBackend {
            fn is_headful(&self) -> bool {
                false
            }
            fn screens(&self) -> Vec<ScreenInfo> {
                Vec::new()
            }
            fn create_window(&self, c: WindowConfig) -> Result<WindowId> {
                HeadlessDisplayBackend.create_window(c)
            }
            fn destroy_window(&self, w: WindowId) -> Result<()> {
                HeadlessDisplayBackend.destroy_window(w)
            }
            fn set_visible(&self, w: WindowId, v: bool) -> Result<()> {
                HeadlessDisplayBackend.set_visible(w, v)
            }
            fn set_bounds(&self, w: WindowId, x: i32, y: i32, wi: u32, h: u32) -> Result<()> {
                HeadlessDisplayBackend.set_bounds(w, x, y, wi, h)
            }
            fn geometry(&self, w: WindowId) -> Option<WindowGeometry> {
                HeadlessDisplayBackend.geometry(w)
            }
            fn set_title(&self, w: WindowId, t: &str) -> Result<()> {
                HeadlessDisplayBackend.set_title(w, t)
            }
            fn set_resizable(&self, w: WindowId, r: bool) -> Result<()> {
                HeadlessDisplayBackend.set_resizable(w, r)
            }
            fn set_decorated(&self, w: WindowId, d: bool) -> Result<()> {
                HeadlessDisplayBackend.set_decorated(w, d)
            }
            fn set_always_on_top(&self, w: WindowId, a: bool) -> Result<()> {
                HeadlessDisplayBackend.set_always_on_top(w, a)
            }
            fn set_state(&self, w: WindowId, s: WindowState) -> Result<()> {
                HeadlessDisplayBackend.set_state(w, s)
            }
            fn state(&self, w: WindowId) -> WindowState {
                HeadlessDisplayBackend.state(w)
            }
            fn set_min_max_size(
                &self,
                w: WindowId,
                min: Option<(u32, u32)>,
                max: Option<(u32, u32)>,
            ) -> Result<()> {
                HeadlessDisplayBackend.set_min_max_size(w, min, max)
            }
            fn set_icon(&self, w: WindowId, wi: u32, h: u32, r: &[u8]) -> Result<()> {
                HeadlessDisplayBackend.set_icon(w, wi, h, r)
            }
            fn set_cursor(&self, w: WindowId, c: CursorKind) -> Result<()> {
                HeadlessDisplayBackend.set_cursor(w, c)
            }
            fn set_opacity(&self, w: WindowId, o: f32) -> Result<()> {
                HeadlessDisplayBackend.set_opacity(w, o)
            }
            fn focus_window(&self, w: WindowId) -> Result<()> {
                HeadlessDisplayBackend.focus_window(w)
            }
            fn to_front(&self, w: WindowId) -> Result<()> {
                HeadlessDisplayBackend.to_front(w)
            }
            fn to_back(&self, w: WindowId) -> Result<()> {
                HeadlessDisplayBackend.to_back(w)
            }
            fn focused_window(&self) -> Option<WindowId> {
                None
            }
            fn window_list(&self) -> Vec<WindowId> {
                Vec::new()
            }
            fn with_surface_mut(
                &self,
                _w: WindowId,
                _f: &mut dyn FnMut(&mut [u32], u32, u32),
            ) -> bool {
                false
            }
            fn with_surface(&self, _w: WindowId, _f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
                false
            }
            fn mark_dirty(&self, _w: WindowId, _r: Option<Rect>) {}
            fn flush(&self, _w: Option<WindowId>) {}
            fn poll_event(&self) -> Option<DisplayEvent> {
                None
            }
            fn wait_event(&self, _t: u64) -> Option<DisplayEvent> {
                None
            }
            fn push_event(&self, _e: DisplayEvent) {}
            fn wakeup(&self) {}
            fn pointer_position(&self) -> (i32, i32) {
                (0, 0)
            }
            fn modifier_state(&self) -> Modifiers {
                Modifiers::empty()
            }
            fn set_pointer_position(&self, x: i32, y: i32) -> Result<()> {
                HeadlessDisplayBackend.set_pointer_position(x, y)
            }
            fn capture_screen(&self, r: Rect) -> Result<Vec<u32>> {
                HeadlessDisplayBackend.capture_screen(r)
            }
            fn beep(&self) {}
            fn clipboard_get(&self) -> Option<ClipboardData> {
                None
            }
            fn clipboard_set(&self, d: ClipboardData) -> Result<()> {
                HeadlessDisplayBackend.clipboard_set(d)
            }
            fn show_file_dialog(&self, r: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
                HeadlessDisplayBackend.show_file_dialog(r)
            }
            fn desktop_action(&self, a: DesktopAction) -> Result<bool> {
                HeadlessDisplayBackend.desktop_action(a)
            }
            fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
                Some(self.0.clone())
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let bridge = Arc::new(MockAudioBridge::default());
        let classes_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("classes");
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[classes_path]))
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .batch_compilation(false)
            .display_backend(Arc::new(AudioBackend(bridge.clone())))
            .build()?;
        let vm = ConcreteVm::new(config).await?;
        let thread = VM::thread_handles(vm.as_ref())
            .get(&1)
            .await
            .expect("primordial thread")
            .thread
            .clone();

        // n_open source stream with default buffer_size (0)
        let src_id = n_open(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(1),
                Value::Int(0),
                Value::Float(16_000.0),
                Value::Int(16),
                Value::Int(2),
                Value::Int(1),
                Value::Int(1),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?
        .expect("src_id")
        .as_i64()?;
        assert!(src_id > 0);

        // n_open target (input) stream with explicit buffer_size
        let tgt_id = n_open(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Float(8_000.0),
                Value::Int(8),
                Value::Int(1),
                Value::Int(1),
                Value::Int(0),
                Value::Int(0),
                Value::Int(64),
            ]),
        )?
        .expect("tgt_id")
        .as_i64()?;

        let pcm = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![0i8, 64, 0, -64]),
        )
        .await?;
        assert_eq!(
            n_write(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(src_id),
                    pcm.clone(),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(0),
                    Value::Float(1.0),
                    Value::Float(1.0),
                ]),
            )?,
            Some(Value::Int(4))
        );
        assert_eq!(bridge.samples_written.load(Ordering::Relaxed), 2);

        // Negative offset / out-of-bounds returns 0
        assert_eq!(
            n_write(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(src_id),
                    pcm.clone(),
                    Value::Int(-1),
                    Value::Int(2),
                    Value::Int(0),
                    Value::Float(1.0),
                    Value::Float(1.0),
                ]),
            )?,
            Some(Value::Int(0))
        );

        // nSetBytePosition & nGetBytePosition
        n_set_byte_position(
            thread.clone(),
            Parameters::new(vec![Value::Long(src_id), Value::Int(1), Value::Long(123)]),
        )?;
        assert_eq!(
            n_get_byte_position(
                thread.clone(),
                Parameters::new(vec![Value::Long(src_id), Value::Int(1), Value::Long(0)]),
            )?,
            Some(Value::Long(123))
        );

        // Push bytes into target buffer, test nAvailable (is_source=false) & nRead
        let audio = vm.resource_manager().get_or_init(AudioState::new)?;
        {
            let guard = audio.audio_handles().read();
            let mut b = guard
                .get(&tgt_id)
                .expect("tgt")
                .buffer
                .lock()
                .expect("lock");
            b.extend([1u8, 2, 3, 4]);
        }
        assert_eq!(
            n_available(
                thread.clone(),
                Parameters::new(vec![Value::Long(tgt_id), Value::Int(0)]),
            )?,
            Some(Value::Int(4))
        );
        assert_eq!(
            n_read(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(tgt_id),
                    pcm,
                    Value::Int(0),
                    Value::Int(3),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Int(3))
        );

        n_close(
            thread.clone(),
            Parameters::new(vec![Value::Long(src_id), Value::Int(1)]),
        )?;
        n_close(
            thread,
            Parameters::new(vec![Value::Long(tgt_id), Value::Int(0)]),
        )?;
        assert_eq!(bridge.closed.load(Ordering::Relaxed), 2);

        // Exercise MockAudioBridge::send_midi & all forwarding DisplayBackend methods on AudioBackend
        bridge.send_midi(&[0x90, 60, 100]);
        let backend = AudioBackend(bridge);
        let wid = WindowId::new(1);
        assert!(!backend.is_headful());
        assert_eq!(backend.screens(), Vec::new());
        let _ = backend.create_window(WindowConfig::default());
        let _ = backend.destroy_window(wid);
        let _ = backend.set_visible(wid, true);
        let _ = backend.set_bounds(wid, 0, 0, 10, 10);
        let _ = backend.geometry(wid);
        let _ = backend.set_title(wid, "t");
        let _ = backend.set_resizable(wid, true);
        let _ = backend.set_decorated(wid, true);
        let _ = backend.set_always_on_top(wid, false);
        let _ = backend.set_state(wid, WindowState::Normal);
        let _ = backend.state(wid);
        let _ = backend.set_min_max_size(wid, None, None);
        let _ = backend.set_icon(wid, 1, 1, &[0, 0, 0, 0]);
        let _ = backend.set_cursor(wid, CursorKind::Default);
        let _ = backend.set_opacity(wid, 1.0);
        let _ = backend.focus_window(wid);
        let _ = backend.to_front(wid);
        let _ = backend.to_back(wid);
        assert!(backend.focused_window().is_none());
        assert_eq!(backend.window_list(), Vec::new());
        assert!(!backend.with_surface_mut(wid, &mut |_, _, _| {}));
        assert!(!backend.with_surface(wid, &mut |_, _, _| {}));
        backend.mark_dirty(wid, None);
        backend.flush(None);
        assert!(backend.poll_event().is_none());
        assert!(backend.wait_event(0).is_none());
        backend.push_event(DisplayEvent::Wakeup);
        backend.wakeup();
        assert_eq!(backend.pointer_position(), (0, 0));
        assert_eq!(backend.modifier_state(), Modifiers::empty());
        let _ = backend.set_pointer_position(0, 0);
        let _ = backend.capture_screen(Rect::default());
        backend.beep();
        assert!(backend.clipboard_get().is_none());
        let _ = backend.clipboard_set(ClipboardData::Text("x".to_string()));
        let _ = backend.show_file_dialog(FileDialogRequest::default());
        let _ = backend.desktop_action(DesktopAction::Browse("https://example.com".to_string()));
        assert!(backend.as_any().is::<AudioBackend>());
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_native_audio_open_write_and_poisoned_buffer() -> Result<()> {
        use crate::com::sun::media::sound::audio_state::{AudioState, AudioStreamHandle};
        use ristretto_classloader::Reference;
        use std::collections::VecDeque;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;

        let (vm, thread) = crate::test::thread().await?;
        let pcm = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![0i8, 64, 0, -64]),
        )
        .await?;

        // Open both source (output) and target (input) without an AudioBridge so
        // start_native_audio_stream is exercised, then close immediately.
        for is_source in [1i32, 0] {
            let id = n_open(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(is_source),
                    Value::Int(0),
                    Value::Float(44_100.0),
                    Value::Int(16),
                    Value::Int(2),
                    Value::Int(4),
                    Value::Int(1),
                    Value::Int(0),
                    Value::Int(128),
                ]),
            )?
            .expect("handle_id")
            .as_i64()?;
            let _ = n_start(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Int(is_source)]),
            )?;
            let _ = n_write(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(id),
                    pcm.clone(),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(0),
                    Value::Float(1.0),
                    Value::Float(1.0),
                ]),
            )?;
            let _ = n_stop(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Int(is_source)]),
            )?;
            let _ = n_close(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Int(is_source)]),
            )?;
        }

        // Insert a native handle with device_available = true to cover buffered n_write backpressure
        let audio = vm.resource_manager().get_or_init(AudioState::new)?;
        let dev_id = audio.next_audio_id();
        audio.audio_handles().write().insert(
            dev_id,
            AudioStreamHandle {
                buffer: Arc::new(Mutex::new(VecDeque::new())),
                sample_rate: 44_100,
                channels: 2,
                sample_size_bits: 16,
                frame_size: 4,
                byte_position: Arc::new(portable_atomic::AtomicI64::new(0)),
                is_source: true,
                is_running: Arc::new(AtomicBool::new(true)),
                buffer_size_bytes: 8,
                close_signal: Arc::new(AtomicBool::new(false)),
                device_available: true,
            },
        );
        assert_eq!(
            n_write(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(dev_id),
                    pcm.clone(),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(0),
                    Value::Float(1.0),
                    Value::Float(1.0),
                ]),
            )?,
            Some(Value::Int(4))
        );
        // Out-of-bounds offset+len returns 0
        assert_eq!(
            n_write(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(dev_id),
                    pcm.clone(),
                    Value::Int(2),
                    Value::Int(10),
                    Value::Int(0),
                    Value::Float(1.0),
                    Value::Float(1.0),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            n_is_still_draining(
                thread.clone(),
                Parameters::new(vec![Value::Long(dev_id), Value::Int(1)]),
            )?,
            Some(Value::from(true))
        );

        // Poisoned mutex covers all buffer lock poison error branches
        let poisoned_buf: Arc<Mutex<VecDeque<u8>>> = Arc::new(Mutex::new(VecDeque::new()));
        let poison_clone = Arc::clone(&poisoned_buf);
        let _ = std::thread::spawn(move || {
            let _guard = poison_clone.lock();
            panic!("intentional poison");
        })
        .join();
        let pos = portable_atomic::AtomicI64::new(0);
        let running = AtomicBool::new(true);
        let mut out = vec![1.0f32; 4];
        let mut resampler = LinearResampler::new(1, 44_100, 48_000);
        resampler.write_resampled_output_samples(&mut out, &poisoned_buf, &pos, &running, 16, 1);
        assert_eq!(out, vec![0.0; 4]);
        out.fill(1.0);
        write_output_samples(&mut out, &poisoned_buf, &pos, &running, 16, 1, 1);
        assert_eq!(out, vec![0.0; 4]);
        read_input_samples(&[0.5, -0.5], &poisoned_buf, &pos, &running);

        let poison_id = audio.next_audio_id();
        audio.audio_handles().write().insert(
            poison_id,
            AudioStreamHandle {
                buffer: poisoned_buf,
                sample_rate: 44_100,
                channels: 1,
                sample_size_bits: 16,
                frame_size: 2,
                byte_position: Arc::new(portable_atomic::AtomicI64::new(0)),
                is_source: true,
                is_running: Arc::new(AtomicBool::new(true)),
                buffer_size_bytes: 16,
                close_signal: Arc::new(AtomicBool::new(false)),
                device_available: true,
            },
        );
        assert!(
            n_available(
                thread.clone(),
                Parameters::new(vec![Value::Long(poison_id), Value::Int(1)]),
            )
            .is_err()
        );
        assert!(
            n_flush(
                thread.clone(),
                Parameters::new(vec![Value::Long(poison_id), Value::Int(1)]),
            )
            .is_err()
        );
        assert!(
            n_is_still_draining(
                thread.clone(),
                Parameters::new(vec![Value::Long(poison_id), Value::Int(1)]),
            )
            .is_err()
        );
        assert!(
            n_read(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(poison_id),
                    pcm.clone(),
                    Value::Int(0),
                    Value::Int(2),
                    Value::Int(0),
                ]),
            )
            .is_err()
        );
        assert!(
            n_write(
                thread,
                Parameters::new(vec![
                    Value::Long(poison_id),
                    pcm,
                    Value::Int(0),
                    Value::Int(2),
                    Value::Int(0),
                    Value::Float(1.0),
                    Value::Float(1.0),
                ]),
            )
            .is_err()
        );
        Ok(())
    }
}
