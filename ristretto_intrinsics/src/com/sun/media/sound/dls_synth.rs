use std::fmt::{Display, Formatter};
use std::mem::{MaybeUninit, size_of};
use std::ptr;

/// An error returned by the macOS DLS synthesizer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    operation: &'static str,
    status: coreaudio_sys::OSStatus,
}

impl Error {
    fn new(operation: &'static str, status: coreaudio_sys::OSStatus) -> Self {
        Self { operation, status }
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Core Audio operation {} failed with status {}",
            self.operation, self.status
        )
    }
}

impl std::error::Error for Error {}

#[derive(Debug)]
struct AudioUnit {
    instance: coreaudio_sys::AudioUnit,
}

// SAFETY: `AudioUnit` owns its Core Audio component instance handle exclusively and does not
// tie it to the creating thread.
unsafe impl Send for AudioUnit {}

impl AudioUnit {
    fn new(component_type: u32, component_subtype: u32) -> Result<Self, Error> {
        let description = coreaudio_sys::AudioComponentDescription {
            componentType: component_type,
            componentSubType: component_subtype,
            componentManufacturer: coreaudio_sys::kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: `description` is initialized, `component` is checked non-null before creating
        // an instance into `instance`, and `assume_init` is only called on a zero status.
        unsafe {
            let component =
                coreaudio_sys::AudioComponentFindNext(ptr::null_mut(), &raw const description);
            if component.is_null() {
                return Err(Error::new("AudioComponentFindNext", -1));
            }
            let mut instance = MaybeUninit::<coreaudio_sys::AudioUnit>::uninit();
            let status = coreaudio_sys::AudioComponentInstanceNew(component, instance.as_mut_ptr());
            if status != 0 {
                return Err(Error::new("AudioComponentInstanceNew", status));
            }
            Ok(Self {
                instance: instance.assume_init(),
            })
        }
    }

    fn initialize(&self) -> Result<(), Error> {
        // SAFETY: `self.instance` is a valid Core Audio component instance owned by `self`.
        let status = unsafe { coreaudio_sys::AudioUnitInitialize(self.instance) };
        if status == 0 {
            Ok(())
        } else {
            Err(Error::new("AudioUnitInitialize", status))
        }
    }
}

impl Drop for AudioUnit {
    fn drop(&mut self) {
        // SAFETY: `self.instance` is a valid Core Audio component instance owned exclusively by
        // `self` and is uninitialized and disposed once here during drop.
        unsafe {
            let _ = coreaudio_sys::AudioUnitUninitialize(self.instance);
            let _ = coreaudio_sys::AudioComponentInstanceDispose(self.instance);
        }
    }
}

/// Apple's native General MIDI DLS synthesizer connected to the default audio output.
#[derive(Debug)]
pub struct DlsSynth {
    synth: AudioUnit,
    output: AudioUnit,
}

impl DlsSynth {
    /// Create and start a DLS synthesizer.
    pub fn new() -> Result<Self, Error> {
        let synth = AudioUnit::new(
            coreaudio_sys::kAudioUnitType_MusicDevice,
            coreaudio_sys::kAudioUnitSubType_DLSSynth,
        )?;
        let output = AudioUnit::new(
            coreaudio_sys::kAudioUnitType_Output,
            coreaudio_sys::kAudioUnitSubType_DefaultOutput,
        )?;
        let connection = coreaudio_sys::AudioUnitConnection {
            sourceAudioUnit: synth.instance,
            sourceOutputNumber: 0,
            destInputNumber: 0,
        };
        let connection_size = u32::try_from(size_of::<coreaudio_sys::AudioUnitConnection>())
            .map_err(|_| Error::new("AudioUnitConnection size", -1))?;
        // SAFETY: `output.instance` and `synth.instance` are valid audio unit instances, and
        // `&raw const connection` points to a valid `AudioUnitConnection` of `connection_size`
        // bytes.
        let status = unsafe {
            coreaudio_sys::AudioUnitSetProperty(
                output.instance,
                coreaudio_sys::kAudioUnitProperty_MakeConnection,
                coreaudio_sys::kAudioUnitScope_Input,
                0,
                (&raw const connection).cast(),
                connection_size,
            )
        };
        if status != 0 {
            return Err(Error::new("AudioUnitSetProperty", status));
        }
        synth.initialize()?;
        output.initialize()?;
        // SAFETY: `output.instance` is a valid, initialized Core Audio output unit.
        let status = unsafe { coreaudio_sys::AudioOutputUnitStart(output.instance) };
        if status != 0 {
            return Err(Error::new("AudioOutputUnitStart", status));
        }
        Ok(Self { synth, output })
    }

    /// Send a three-byte MIDI channel message to the synthesizer.
    pub fn send_short_message(&mut self, status: u8, data1: u8, data2: u8) -> Result<(), Error> {
        // SAFETY: `self.synth.instance` is a valid, initialized DLS MusicDevice audio unit.
        let result = unsafe {
            coreaudio_sys::MusicDeviceMIDIEvent(
                self.synth.instance,
                u32::from(status),
                u32::from(data1),
                u32::from(data2),
                0,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(Error::new("MusicDeviceMIDIEvent", result))
        }
    }

    /// Send a system-exclusive MIDI message to the synthesizer.
    pub fn send_system_exclusive(&mut self, message: &[u8]) -> Result<(), Error> {
        let length = u32::try_from(message.len())
            .map_err(|_| Error::new("system-exclusive message length", -1))?;
        // SAFETY: `self.synth.instance` is a valid DLS MusicDevice audio unit, and `message` is
        // readable for `length` bytes.
        let result = unsafe {
            coreaudio_sys::MusicDeviceSysEx(self.synth.instance, message.as_ptr(), length)
        };
        if result == 0 {
            Ok(())
        } else {
            Err(Error::new("MusicDeviceSysEx", result))
        }
    }
}

impl Drop for DlsSynth {
    fn drop(&mut self) {
        // SAFETY: `self.output.instance` is a valid Core Audio output unit owned by `self` and
        // dropped after this `Drop::drop` finishes.
        let _ = unsafe { coreaudio_sys::AudioOutputUnitStop(self.output.instance) };
    }
}
