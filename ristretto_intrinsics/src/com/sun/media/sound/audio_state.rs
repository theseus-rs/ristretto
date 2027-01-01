#[cfg(all(
    not(target_family = "wasm"),
    any(feature = "audio-cpal", target_os = "linux", test)
))]
use parking_lot::MutexGuard as FastMutexGuard;
use parking_lot::{Mutex as FastMutex, RwLock};
use portable_atomic::AtomicI64;
use std::collections::HashMap;
#[cfg(not(target_family = "wasm"))]
use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

struct RingBufferInner {
    slots: Box<[u8]>,
    head: usize,
    len: usize,
    flush_generation: u64,
}

impl RingBufferInner {
    #[inline]
    fn capacity(&self) -> usize {
        self.slots.len()
    }

    #[cfg(not(target_family = "wasm"))]
    #[inline]
    fn tail_index(&self) -> usize {
        let cap = self.capacity();
        let rem = cap - self.head;
        if self.len < rem {
            self.head + self.len
        } else {
            self.len - rem
        }
    }

    #[inline]
    fn advance_head(&mut self, count: usize) {
        let cap = self.capacity();
        let rem = cap - self.head;
        self.head = if count < rem {
            self.head + count
        } else {
            count - rem
        };
        self.len -= count;
    }

    #[cfg(not(target_family = "wasm"))]
    fn write_slice_aligned(&mut self, src: &[u8], frame_align: usize) -> usize {
        let align = frame_align.max(1);
        let free = self.capacity().saturating_sub(self.len);
        let to_write = (free.min(src.len()) / align) * align;
        if to_write == 0 {
            return 0;
        }
        let tail = self.tail_index();
        let first = to_write.min(self.capacity() - tail);
        if let (Some(dst), Some(src_part)) =
            (self.slots.get_mut(tail..tail + first), src.get(..first))
        {
            dst.copy_from_slice(src_part);
        }
        let rest = to_write - first;
        if rest > 0
            && let (Some(dst), Some(src_part)) =
                (self.slots.get_mut(..rest), src.get(first..to_write))
        {
            dst.copy_from_slice(src_part);
        }
        self.len += to_write;
        to_write
    }

    #[cfg(all(
        not(target_family = "wasm"),
        any(feature = "audio-cpal", target_os = "linux", test)
    ))]
    #[inline]
    fn pop_byte(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let byte = self.slots.get(self.head).copied().unwrap_or(0);
        self.advance_head(1);
        Some(byte)
    }

    #[cfg(all(
        not(target_family = "wasm"),
        any(feature = "audio-cpal", target_os = "linux", test)
    ))]
    #[inline]
    fn pop_bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        if self.len < N {
            return None;
        }
        let cap = self.capacity();
        let mut out = [0u8; N];
        let mut idx = self.head;
        for dst in &mut out {
            *dst = self.slots.get(idx).copied().unwrap_or(0);
            idx += 1;
            if idx == cap {
                idx = 0;
            }
        }
        self.advance_head(N);
        Some(out)
    }

    fn drain_up_to(&mut self, max_bytes: usize) -> Vec<u8> {
        let count = self.len.min(max_bytes);
        if count == 0 {
            return Vec::new();
        }
        let mut out = vec![0u8; count];
        let first = count.min(self.capacity() - self.head);
        if let (Some(src), Some(dst)) = (
            self.slots.get(self.head..self.head + first),
            out.get_mut(..first),
        ) {
            dst.copy_from_slice(src);
        }
        let rest = count - first;
        if rest > 0
            && let (Some(src), Some(dst)) = (self.slots.get(..rest), out.get_mut(first..count))
        {
            dst.copy_from_slice(src);
        }
        self.advance_head(count);
        out
    }

    #[cfg(test)]
    fn snapshot(&self) -> Vec<u8> {
        let count = self.len;
        if count == 0 {
            return Vec::new();
        }
        let mut out = vec![0u8; count];
        let first = count.min(self.capacity() - self.head);
        if let (Some(src), Some(dst)) = (
            self.slots.get(self.head..self.head + first),
            out.get_mut(..first),
        ) {
            dst.copy_from_slice(src);
        }
        let rest = count - first;
        if rest > 0
            && let (Some(src), Some(dst)) = (self.slots.get(..rest), out.get_mut(first..count))
        {
            dst.copy_from_slice(src);
        }
        out
    }
}

/// Guard holding exclusive access to an [`AudioRingBuffer`] for atomic whole-frame reads.
#[cfg(all(
    not(target_family = "wasm"),
    any(feature = "audio-cpal", target_os = "linux", test)
))]
pub(crate) struct AudioRingBufferGuard<'a> {
    guard: FastMutexGuard<'a, RingBufferInner>,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(feature = "audio-cpal", target_os = "linux", test)
))]
impl AudioRingBufferGuard<'_> {
    /// Number of buffered bytes currently readable.
    #[inline]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.guard.len
    }

    /// Monotonic flush counter incremented on every [`AudioRingBuffer::clear`].
    #[inline]
    #[must_use]
    pub(crate) fn flush_generation(&self) -> u64 {
        self.guard.flush_generation
    }

    /// Pops a single byte if available.
    #[inline]
    pub(crate) fn pop_byte(&mut self) -> Option<u8> {
        self.guard.pop_byte()
    }

    /// Atomically pops `N` contiguous bytes (an entire multi-byte PCM sample) or returns `None`
    /// without consuming partial bytes.
    #[inline]
    pub(crate) fn pop_bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.guard.pop_bytes::<N>()
    }
}

/// Fixed-capacity synchronized byte ring buffer for PCM streaming between Java audio threads
/// (`nWrite`, `nFlush`, `nRead`) and native audio playback/capture threads.
pub(crate) struct AudioRingBuffer {
    inner: FastMutex<RingBufferInner>,
}

impl AudioRingBuffer {
    /// Allocates a ring buffer able to hold up to `logical_capacity` bytes before applying
    /// backpressure to `DirectAudioDevice.nWrite`.
    #[must_use]
    pub(crate) fn new(logical_capacity: usize) -> Self {
        let cap = logical_capacity.max(1);
        Self {
            inner: FastMutex::new(RingBufferInner {
                slots: vec![0u8; cap].into_boxed_slice(),
                head: 0,
                len: 0,
                flush_generation: 0,
            }),
        }
    }

    /// Number of buffered bytes currently readable.
    #[inline]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().len
    }

    /// Returns `true` when no bytes are buffered.
    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.inner.lock().len == 0
    }

    /// Remaining writable byte capacity before backpressure engages.
    #[inline]
    #[must_use]
    pub(crate) fn available_write(&self) -> usize {
        let guard = self.inner.lock();
        guard.capacity().saturating_sub(guard.len)
    }

    /// Monotonic counter incremented on every [`Self::clear`] call.
    #[cfg(target_os = "linux")]
    #[inline]
    #[must_use]
    pub(crate) fn flush_generation(&self) -> u64 {
        self.inner.lock().flush_generation
    }

    /// Drops all buffered bytes atomically with respect to concurrent readers and writers.
    #[inline]
    pub(crate) fn clear(&self) {
        let mut guard = self.inner.lock();
        guard.head = 0;
        guard.len = 0;
        guard.flush_generation = guard.flush_generation.wrapping_add(1);
    }

    /// Appends up to `src.len()` bytes without blocking and returns the number written.
    #[cfg(all(not(target_family = "wasm"), any(feature = "audio-cpal", test)))]
    pub(crate) fn write_slice(&self, src: &[u8]) -> usize {
        self.write_slice_aligned(src, 1)
    }

    /// Appends the largest whole multiple of `frame_align` bytes from `src` that fits in the
    /// remaining capacity, preventing partial-frame writes that could invert audio channels.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn write_slice_aligned(&self, src: &[u8], frame_align: usize) -> usize {
        self.inner.lock().write_slice_aligned(src, frame_align)
    }

    /// Acquires exclusive access for atomic whole-frame audio consumption.
    #[cfg(all(
        not(target_family = "wasm"),
        any(feature = "audio-cpal", target_os = "linux", test)
    ))]
    #[inline]
    pub(crate) fn lock(&self) -> AudioRingBufferGuard<'_> {
        AudioRingBufferGuard {
            guard: self.inner.lock(),
        }
    }

    /// Reads up to `max_bytes` bytes out of the ring buffer into a fresh `Vec`.
    pub(crate) fn drain_up_to(&self, max_bytes: usize) -> Vec<u8> {
        self.inner.lock().drain_up_to(max_bytes)
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Vec<u8> {
        self.inner.lock().snapshot()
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
    #[cfg(not(target_family = "wasm"))]
    pub worker_thread: Option<std::thread::JoinHandle<()>>,
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub audio_context: Option<WasmValue<web_sys::AudioContext>>,
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    pub schedule_time: f64,
}

#[cfg(not(target_family = "wasm"))]
impl Drop for AudioStreamHandle {
    fn drop(&mut self) {
        self.close_signal.store(true, Ordering::Release);
        if let Some(worker) = self.worker_thread.take() {
            worker.thread().unpark();
            if worker.thread().id() != std::thread::current().id() {
                let _ = worker.join();
            }
        }
    }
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
