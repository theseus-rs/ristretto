#[cfg(target_os = "linux")]
pub(crate) mod alsa_ioctl;
pub mod audio_state;
pub mod directaudiodevice;
pub mod directaudiodeviceprovider;
#[cfg(all(target_os = "macos", feature = "audio-cpal"))]
#[expect(unsafe_code, reason = "Core Audio is exposed through a safe wrapper")]
mod dls_synth;
pub mod midiindevice;
pub mod midiindeviceprovider;
pub mod midioutdevice;
pub mod midioutdeviceprovider;
#[cfg(target_os = "linux")]
pub(crate) mod oss_ioctl;
pub mod platform;
pub mod portmixer;
pub mod portmixerprovider;
