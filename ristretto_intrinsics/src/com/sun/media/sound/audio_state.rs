use parking_lot::RwLock;
use portable_atomic::AtomicI64;
use std::collections::HashMap;
#[cfg(not(target_family = "wasm"))]
use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

/// Lock-free single-producer/single-consumer byte ring buffer for zero-contention PCM streaming
/// between Java audio writer threads (e.g. `"JPC Audio"`) and real-time audio output threads.
pub(crate) struct AudioRingBuffer {
    slots: Box<[AtomicU8]>,
    mask: usize,
    logical_capacity: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

impl AudioRingBuffer {
    /// Allocates a ring buffer able to hold up to `logical_capacity` bytes before applying
    /// backpressure to `DirectAudioDevice.nWrite`.
    #[must_use]
    pub(crate) fn new(logical_capacity: usize) -> Self {
        let cap = logical_capacity.max(1);
        let pow2 = cap.next_power_of_two().max(64);
        let slots: Vec<AtomicU8> = std::iter::repeat_with(|| AtomicU8::new(0))
            .take(pow2)
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: pow2 - 1,
            logical_capacity: cap,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Number of buffered bytes currently readable.
    #[inline]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        tail.wrapping_sub(head).min(self.logical_capacity)
    }

    /// Returns `true` when no bytes are buffered.
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remaining writable byte capacity before backpressure engages.
    #[inline]
    #[must_use]
    pub(crate) fn available_write(&self) -> usize {
        self.logical_capacity.saturating_sub(self.len())
    }

    /// Drops all buffered bytes.
    #[inline]
    pub(crate) fn clear(&self) {
        let tail = self.tail.load(Ordering::Acquire);
        self.head.store(tail, Ordering::Release);
    }

    /// Appends up to `src.len()` bytes without blocking and returns the number written.
    pub(crate) fn write_slice(&self, src: &[u8]) -> usize {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Relaxed);
        let used = tail.wrapping_sub(head).min(self.logical_capacity);
        let to_write = self.logical_capacity.saturating_sub(used).min(src.len());
        for (i, &byte) in src.iter().take(to_write).enumerate() {
            let slot_idx = tail.wrapping_add(i) & self.mask;
            if let Some(slot) = self.slots.get(slot_idx) {
                slot.store(byte, Ordering::Relaxed);
            }
        }
        self.tail
            .store(tail.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// Pops a single byte if available.
    #[inline]
    pub(crate) fn pop_byte(&self) -> Option<u8> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if tail.wrapping_sub(head) == 0 {
            return None;
        }
        let byte = self
            .slots
            .get(head & self.mask)
            .map_or(0, |slot| slot.load(Ordering::Relaxed));
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(byte)
    }

    /// Atomically pops `N` contiguous bytes (an entire multi-byte PCM sample) or returns `None`
    /// without consuming partial bytes.
    #[inline]
    pub(crate) fn pop_bytes<const N: usize>(&self) -> Option<[u8; N]> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if tail.wrapping_sub(head) < N {
            return None;
        }
        let mut out = [0u8; N];
        for (i, dst) in out.iter_mut().enumerate() {
            *dst = self
                .slots
                .get(head.wrapping_add(i) & self.mask)
                .map_or(0, |slot| slot.load(Ordering::Relaxed));
        }
        self.head.store(head.wrapping_add(N), Ordering::Release);
        Some(out)
    }

    /// Reads up to `max_bytes` bytes out of the ring buffer into a fresh `Vec`.
    pub(crate) fn drain_up_to(&self, max_bytes: usize) -> Vec<u8> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let count = tail
            .wrapping_sub(head)
            .min(self.logical_capacity)
            .min(max_bytes);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let byte = self
                .slots
                .get(head.wrapping_add(i) & self.mask)
                .map_or(0, |slot| slot.load(Ordering::Relaxed));
            out.push(byte);
        }
        self.head.store(head.wrapping_add(count), Ordering::Release);
        out
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Acquire);
        let count = tail.wrapping_sub(head).min(self.logical_capacity);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let byte = self
                .slots
                .get(head.wrapping_add(i) & self.mask)
                .map_or(0, |slot| slot.load(Ordering::Relaxed));
            out.push(byte);
        }
        out
    }
}

/// A wrapper that allows `!Send + !Sync` types to be stored in `Send + Sync` containers.
///
/// # Safety
///
/// This is only used on WASM targets, which are single-threaded. The `Send` and `Sync`
/// implementations are safe because there is no concurrent access in a single-threaded environment.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) struct WasmValue<T>(T);

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[expect(unsafe_code)]
#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "WASM targets are single-threaded, so wrapped JS handles cannot cross threads"
)]
// SAFETY: WASM targets are single-threaded; no concurrent access is possible.
unsafe impl<T> Send for WasmValue<T> {}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
// SAFETY: WASM targets are single-threaded; no concurrent access is possible.
#[expect(unsafe_code)]
unsafe impl<T> Sync for WasmValue<T> {}

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
impl<T> WasmValue<T> {
    /// Create a new `WasmValue` wrapping the given value.
    pub fn new(value: T) -> Self {
        Self(value)
    }

    /// Get a reference to the inner value.
    pub fn inner(&self) -> &T {
        &self.0
    }
}

/// Internal handle for audio streams, used to manage state across FFI boundaries.
#[cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::struct_excessive_bools,
        reason = "tracks independent PCM stream format flags (source, signed, big-endian, availability)"
    )
)]
pub(crate) struct AudioStreamHandle {
    pub buffer: Arc<AudioRingBuffer>,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_size_bits: u32,
    pub frame_size: u32,
    pub byte_position: Arc<AtomicI64>,
    pub is_source: bool,
    pub is_signed: bool,
    pub is_big_endian: bool,
    pub is_running: Arc<AtomicBool>,
    pub buffer_size_bytes: usize,
    pub close_signal: Arc<AtomicBool>,
    #[cfg(not(target_family = "wasm"))]
    pub device_available: bool,
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub audio_context: Option<WasmValue<web_sys::AudioContext>>,
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub schedule_time: f64,
}

/// Internal handle for MIDI input streams, used to manage state across FFI boundaries.
#[cfg(not(target_family = "wasm"))]
pub(crate) struct MidiInHandle {
    pub messages: Arc<Mutex<VecDeque<Vec<u8>>>>,
    pub start_time: std::time::Instant,
    pub is_started: bool,
    pub close_signal: Arc<AtomicBool>,
}

/// Internal handle for MIDI input streams in WASM, used to manage state across FFI boundaries.
#[cfg(target_family = "wasm")]
pub(crate) struct MidiInHandle {
    pub start_time_ms: f64,
    pub messages: Vec<Vec<u8>>,
    pub is_started: bool,
    pub close_signal: Arc<AtomicBool>,
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub midi_input: Option<WasmValue<web_sys::MidiInput>>,
}

/// Internal handle for MIDI output streams, used to manage state across FFI boundaries.
#[cfg(not(target_family = "wasm"))]
pub(crate) enum MidiOutConnection {
    #[cfg(feature = "audio-cpal")]
    Device(midir::MidiOutputConnection),
    #[cfg(all(target_os = "macos", feature = "audio-cpal"))]
    DlsSynth(super::dls_synth::DlsSynth),
    #[cfg(not(feature = "audio-cpal"))]
    None,
}

#[cfg(not(target_family = "wasm"))]
pub(crate) struct MidiOutHandle {
    pub connection: Mutex<Option<MidiOutConnection>>,
    pub start_time: std::time::Instant,
}

/// Internal handle for MIDI output streams in WASM, used to manage state across FFI boundaries.
#[cfg(target_family = "wasm")]
pub(crate) struct MidiOutHandle {
    pub start_time_ms: f64,
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub midi_output: Option<WasmValue<web_sys::MidiOutput>>,
}

/// Internal handle for port mixers, used to manage state across FFI boundaries.
pub(crate) struct PortMixerHandle {
    pub name: String,
    pub volume: f32,
    pub mute: bool,
}

/// Per-VM audio and MIDI state.
pub(crate) struct AudioState {
    audio_handles: RwLock<HashMap<i64, AudioStreamHandle>>,
    next_audio_id: AtomicI64,
    midi_in_handles: RwLock<HashMap<i64, MidiInHandle>>,
    next_midi_in_id: AtomicI64,
    midi_out_handles: RwLock<HashMap<i64, MidiOutHandle>>,
    next_midi_out_id: AtomicI64,
    port_mixer_handles: RwLock<HashMap<i64, PortMixerHandle>>,
    next_port_mixer_id: AtomicI64,
}

impl AudioState {
    /// Create a new `AudioState` with empty maps and ID counters starting at 1.
    pub fn new() -> Self {
        Self {
            audio_handles: RwLock::new(HashMap::new()),
            next_audio_id: AtomicI64::new(1),
            midi_in_handles: RwLock::new(HashMap::new()),
            next_midi_in_id: AtomicI64::new(1),
            midi_out_handles: RwLock::new(HashMap::new()),
            next_midi_out_id: AtomicI64::new(1),
            port_mixer_handles: RwLock::new(HashMap::new()),
            next_port_mixer_id: AtomicI64::new(1),
        }
    }

    /// Get a reference to the audio stream handles map.
    pub fn audio_handles(&self) -> &RwLock<HashMap<i64, AudioStreamHandle>> {
        &self.audio_handles
    }

    /// Generate a new unique ID for an audio stream.
    pub fn next_audio_id(&self) -> i64 {
        self.next_audio_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Get a reference to the MIDI input stream handles map.
    pub fn midi_in_handles(&self) -> &RwLock<HashMap<i64, MidiInHandle>> {
        &self.midi_in_handles
    }

    /// Generate a new unique ID for a MIDI input stream.
    pub fn next_midi_in_id(&self) -> i64 {
        self.next_midi_in_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Get a reference to the MIDI output stream handles map.
    pub fn midi_out_handles(&self) -> &RwLock<HashMap<i64, MidiOutHandle>> {
        &self.midi_out_handles
    }

    /// Generate a new unique ID for a MIDI output stream.
    pub fn next_midi_out_id(&self) -> i64 {
        self.next_midi_out_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Get a reference to the port mixer handles map.
    pub fn port_mixer_handles(&self) -> &RwLock<HashMap<i64, PortMixerHandle>> {
        &self.port_mixer_handles
    }

    pub fn next_port_mixer_id(&self) -> i64 {
        self.next_port_mixer_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Get a list of all available audio devices on the system.
#[cfg(all(not(target_family = "wasm"), feature = "audio-cpal"))]
pub(crate) fn get_all_audio_devices() -> Vec<cpal::Device> {
    use cpal::traits::HostTrait;
    let host = cpal::default_host();
    let mut devices = Vec::new();
    if let Ok(output_devices) = host.output_devices() {
        devices.extend(output_devices);
    }
    if let Ok(input_devices) = host.input_devices() {
        devices.extend(input_devices);
    }
    devices
}

/// Get the default audio output device, if available.
#[cfg(all(not(target_family = "wasm"), feature = "audio-cpal"))]
pub(crate) fn get_audio_device_by_index(index: usize) -> Option<cpal::Device> {
    let devices = get_all_audio_devices();
    devices.into_iter().nth(index)
}

/// Get the number of available MIDI input ports on the system.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn get_midi_in_port_count() -> usize {
    #[cfg(feature = "audio-cpal")]
    {
        midir::MidiInput::new("ristretto-probe").map_or(0, |midi_in| midi_in.port_count())
    }
    #[cfg(not(feature = "audio-cpal"))]
    {
        0
    }
}

/// Get the name of the MIDI input port at the specified index, if available.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn get_midi_in_port_name(index: usize) -> Option<String> {
    #[cfg(feature = "audio-cpal")]
    {
        let midi_in = midir::MidiInput::new("ristretto-probe").ok()?;
        let ports = midi_in.ports();
        let port = ports.get(index)?;
        midi_in.port_name(port).ok()
    }
    #[cfg(not(feature = "audio-cpal"))]
    {
        let _ = index;
        None
    }
}

/// Get the number of available MIDI output ports on the system.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn get_midi_out_port_count() -> usize {
    #[cfg(feature = "audio-cpal")]
    {
        let port_count =
            midir::MidiOutput::new("ristretto-probe").map_or(0, |midi_out| midi_out.port_count());
        #[cfg(target_os = "macos")]
        return port_count + 1;
        #[cfg(not(target_os = "macos"))]
        port_count
    }
    #[cfg(not(feature = "audio-cpal"))]
    {
        0
    }
}

/// Get the name of the MIDI output port at the specified index, if available.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn get_midi_out_port_name(index: usize) -> Option<String> {
    #[cfg(feature = "audio-cpal")]
    {
        let midi_out = midir::MidiOutput::new("ristretto-probe").ok();
        #[cfg(target_os = "macos")]
        let port_count = midi_out.as_ref().map_or(0, midir::MidiOutput::port_count);
        if let Some(midi_out) = midi_out {
            let ports = midi_out.ports();
            if let Some(port) = ports.get(index) {
                return midi_out.port_name(port).ok();
            }
        }
        #[cfg(target_os = "macos")]
        if index == port_count {
            return Some("Apple DLS Synth".to_string());
        }
        None
    }
    #[cfg(not(feature = "audio-cpal"))]
    {
        let _ = index;
        None
    }
}

/// Get the current time in microseconds from the browser's Performance API.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub(crate) fn performance_now_micros() -> i64 {
    use wasm_bindgen::JsCast;
    web_sys::window()
        .and_then(|w| {
            let p = js_sys::Reflect::get(&w, &"performance".into()).ok()?;
            p.dyn_ref::<web_sys::Performance>().map(|p| {
                #[expect(clippy::cast_possible_truncation)]
                let micros = (p.now() * 1000.0) as i64;
                micros
            })
        })
        .unwrap_or(0)
}

/// WASI has no browser Performance API, so headless MIDI handles use a zero timestamp.
#[cfg(target_os = "wasi")]
pub(crate) fn performance_now_micros() -> i64 {
    0
}
