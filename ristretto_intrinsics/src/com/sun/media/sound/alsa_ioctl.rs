//! Pure-Rust Linux ALSA kernel `ioctl` PCM playback backend (`/dev/snd/pcmC*D*p`).
//!
//! Talks directly to the Linux kernel ALSA PCM driver (`sound/asound.h` ABI) without linking
//! `libasound.so`, enabling native `S16_BE` hardware audio output on static `powerpc64-unknown-linux-musl`
//! PS3 builds (`snd_ps3`) as well as direct fallback on `gnu` systems.

#![expect(
    unsafe_code,
    reason = "invokes Linux kernel ALSA SNDRV_PCM_IOCTL_* ioctls on owned PCM file descriptors"
)]

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

// Verified against Linux `<sound/asound.h>` on both x86_64 and powerpc64.
const SNDRV_PCM_ACCESS_RW_INTERLEAVED: u32 = 3;
const SNDRV_PCM_FORMAT_S16_LE: u32 = 2;
const SNDRV_PCM_FORMAT_S16_BE: u32 = 3;
const SNDRV_PCM_SUBFORMAT_STD: u32 = 0;

// Indices into `SndPcmHwParams::masks` (0..3).
const HW_PARAM_ACCESS: usize = 0;
const HW_PARAM_FORMAT: usize = 1;
const HW_PARAM_SUBFORMAT: usize = 2;

// Indices into `SndPcmHwParams::intervals` (relative to `SNDRV_PCM_HW_PARAM_FIRST_INTERVAL = 8`).
const HW_PARAM_FIRST_INTERVAL: usize = 8;
const HW_PARAM_CHANNELS: usize = 10 - HW_PARAM_FIRST_INTERVAL; // 2
const HW_PARAM_RATE: usize = 11 - HW_PARAM_FIRST_INTERVAL; // 3
const HW_PARAM_PERIOD_SIZE: usize = 13 - HW_PARAM_FIRST_INTERVAL; // 5
const HW_PARAM_BUFFER_SIZE: usize = 17 - HW_PARAM_FIRST_INTERVAL; // 9

// Exact Linux ALSA PCM ioctl request numbers (note: PowerPC uses BSD-style _IOC direction bits).
#[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
const SNDRV_PCM_IOCTL_PREPARE: u32 = 0x2000_4140;
#[cfg(not(any(target_arch = "powerpc", target_arch = "powerpc64")))]
const SNDRV_PCM_IOCTL_PREPARE: u32 = 0x0000_4140;

#[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
const SNDRV_PCM_IOCTL_DROP: u32 = 0x2000_4143;
#[cfg(not(any(target_arch = "powerpc", target_arch = "powerpc64")))]
const SNDRV_PCM_IOCTL_DROP: u32 = 0x0000_4143;

#[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
const SNDRV_PCM_IOCTL_WRITEI_FRAMES: u32 = 0x8018_4150;
#[cfg(not(any(target_arch = "powerpc", target_arch = "powerpc64")))]
const SNDRV_PCM_IOCTL_WRITEI_FRAMES: u32 = 0x4018_4150;

const SNDRV_PCM_IOCTL_HW_REFINE: u32 = 0xc260_4110;
const SNDRV_PCM_IOCTL_HW_PARAMS: u32 = 0xc260_4111;
const SNDRV_PCM_IOCTL_SW_PARAMS: u32 = 0xc088_4113;

/// Converts a 32-bit Linux kernel `ioctl` request code into `libc::Ioctl` preserving all 32 bits.
///
/// Linux `glibc` defines `libc::Ioctl` as `c_ulong`, whereas `musl` defines it as `c_int`.
/// High-bit ioctls (`0x8000_0000`..=`0xffff_ffff`) must preserve their bit pattern on `musl`
/// rather than failing signed range conversion.
#[cfg(target_env = "musl")]
#[inline]
const fn ioctl_req(req: u32) -> libc::Ioctl {
    req.cast_signed()
}

#[cfg(not(target_env = "musl"))]
#[inline]
fn ioctl_req(req: u32) -> libc::Ioctl {
    libc::c_ulong::from(req)
}

/// `struct snd_mask` (32 bytes).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndMask {
    bits: [u32; 8],
}

impl SndMask {
    const fn any() -> Self {
        Self {
            bits: [u32::MAX; 8],
        }
    }

    fn single(bit: u32) -> Self {
        let mut bits = [0u32; 8];
        let word = (bit / 32) as usize;
        if let Some(slot) = bits.get_mut(word) {
            *slot = 1u32 << (bit % 32);
        }
        Self { bits }
    }
}

/// `struct snd_interval` (12 bytes).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndInterval {
    min: u32,
    max: u32,
    flags: u32,
}

impl SndInterval {
    const INTEGER_FLAG: u32 = 1 << 2;

    const fn any() -> Self {
        Self {
            min: 0,
            max: u32::MAX,
            flags: 0,
        }
    }

    const fn range(min: u32, max: u32) -> Self {
        Self {
            min,
            max,
            flags: Self::INTEGER_FLAG,
        }
    }

    const fn exact(val: u32) -> Self {
        Self::range(val, val)
    }
}

/// `struct snd_pcm_hw_params` (608 bytes on 64-bit Linux).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndPcmHwParams {
    flags: u32,
    masks: [SndMask; 3],
    mres: [SndMask; 5],
    intervals: [SndInterval; 12],
    ires: [SndInterval; 9],
    rmask: u32,
    cmask: u32,
    info: u32,
    msbits: u32,
    rate_num: u32,
    rate_den: u32,
    fifo_size: usize,
    reserved: [u8; 64],
}

impl SndPcmHwParams {
    fn any() -> Self {
        Self {
            flags: 0,
            masks: [SndMask::any(); 3],
            mres: [SndMask { bits: [0; 8] }; 5],
            intervals: [SndInterval::any(); 12],
            ires: [SndInterval {
                min: 0,
                max: 0,
                flags: 0,
            }; 9],
            rmask: u32::MAX,
            cmask: 0,
            info: 0,
            msbits: 0,
            rate_num: 0,
            rate_den: 0,
            fifo_size: 0,
            reserved: [0; 64],
        }
    }
}

/// `struct snd_pcm_sw_params` (136 bytes on 64-bit Linux).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndPcmSwParams {
    tstamp_mode: i32,
    period_step: u32,
    sleep_min: u32,
    _pad0: u32,
    avail_min: usize,
    xfer_align: usize,
    start_threshold: usize,
    stop_threshold: usize,
    silence_threshold: usize,
    silence_size: usize,
    boundary: usize,
    proto: u32,
    tstamp_type: u32,
    reserved: [u8; 56],
}

/// `struct snd_xferi` (24 bytes on 64-bit Linux).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndXferi {
    result: isize,
    buf: *const u8,
    frames: usize,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SndMask>() == 32);
    assert!(size_of::<SndInterval>() == 12);
    assert!(size_of::<SndPcmHwParams>() == 608);
    assert!(size_of::<SndPcmSwParams>() == 136);
    assert!(size_of::<SndXferi>() == 24);
    assert!(std::mem::offset_of!(SndPcmHwParams, masks) == 4);
    assert!(std::mem::offset_of!(SndPcmHwParams, intervals) == 260);
    assert!(std::mem::offset_of!(SndPcmHwParams, rmask) == 512);
    assert!(std::mem::offset_of!(SndPcmHwParams, info) == 520);
};

/// Active Linux kernel ALSA PCM playback stream negotiated via `SNDRV_PCM_IOCTL_*`.
pub(crate) struct AlsaIoctlPcm {
    file: File,
    pub sample_rate: u32,
    pub channels: u16,
    pub period_frames: usize,
    pub hardware_big_endian: bool,
    scratch_bytes: Vec<u8>,
}

impl AlsaIoctlPcm {
    /// Opens the first available Linux ALSA playback device (`/dev/snd/pcmC*D*p` or
    /// `RISTRETTO_ALSA_DEV`) and negotiates interleaved 16-bit PCM (`S16_BE` preferred on
    /// big-endian hosts such as PS3 `snd_ps3`, `S16_LE` preferred on little-endian hosts).
    pub(crate) fn open(preferred_rate: u32, preferred_channels: u16) -> io::Result<Self> {
        let mut candidates = Vec::new();
        if let Ok(explicit) = std::env::var("RISTRETTO_ALSA_DEV")
            && !explicit.trim().is_empty()
        {
            candidates.push(explicit);
        }
        candidates.extend([
            "/dev/snd/pcmC0D0p".to_owned(),
            "/dev/snd/pcmC0D1p".to_owned(),
            "/dev/snd/pcmC1D0p".to_owned(),
        ]);

        let mut last_err = io::Error::new(io::ErrorKind::NotFound, "no ALSA PCM device found");
        for path in candidates {
            match Self::open_path(Path::new(&path), preferred_rate, preferred_channels) {
                Ok(pcm) => return Ok(pcm),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn open_path(path: &Path, preferred_rate: u32, preferred_channels: u16) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();

        // Try native-endian S16 first (`S16_BE` on PS3 `snd_ps3`), then opposite-endian S16.
        let formats = if cfg!(target_endian = "big") {
            [
                (SNDRV_PCM_FORMAT_S16_BE, true),
                (SNDRV_PCM_FORMAT_S16_LE, false),
            ]
        } else {
            [
                (SNDRV_PCM_FORMAT_S16_LE, false),
                (SNDRV_PCM_FORMAT_S16_BE, true),
            ]
        };

        let mut last_err = io::Error::other("ALSA hw_params negotiation failed");
        for (fmt, hw_be) in formats {
            match Self::configure_stream(fd, fmt, preferred_rate, preferred_channels) {
                Ok((sample_rate, channels, period_frames)) => {
                    let scratch_bytes =
                        vec![0u8; period_frames.saturating_mul(usize::from(channels)) * 2];
                    return Ok(Self {
                        file,
                        sample_rate,
                        channels,
                        period_frames,
                        hardware_big_endian: hw_be,
                        scratch_bytes,
                    });
                }
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn ioctl_hw(fd: libc::c_int, req: u32, params: &mut SndPcmHwParams) -> io::Result<()> {
        // SAFETY: `fd` is a live ALSA PCM descriptor and `params` has the exact kernel ABI layout.
        let rc = unsafe { libc::ioctl(fd, ioctl_req(req), params) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn configure_stream(
        fd: libc::c_int,
        pcm_format: u32,
        preferred_rate: u32,
        preferred_channels: u16,
    ) -> io::Result<(u32, u16, usize)> {
        // 1. Refine supported ranges for interleaved S16 format.
        let mut params = SndPcmHwParams::any();
        params.masks[HW_PARAM_ACCESS] = SndMask::single(SNDRV_PCM_ACCESS_RW_INTERLEAVED);
        params.masks[HW_PARAM_FORMAT] = SndMask::single(pcm_format);
        params.masks[HW_PARAM_SUBFORMAT] = SndMask::single(SNDRV_PCM_SUBFORMAT_STD);
        Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut params)?;

        // 2. Clamp channels and sample rate into hardware-supported intervals.
        let ch_iv = params.intervals[HW_PARAM_CHANNELS];
        let want_ch =
            u32::from(preferred_channels.max(1)).clamp(ch_iv.min.max(1), ch_iv.max.max(1));
        params.intervals[HW_PARAM_CHANNELS] = SndInterval::exact(want_ch);
        params.rmask = u32::MAX;
        Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut params)?;

        let rate_iv = params.intervals[HW_PARAM_RATE];
        let want_rate = preferred_rate
            .max(8000)
            .clamp(rate_iv.min.max(8000), rate_iv.max.max(8000));
        // Pick nearest supported rate (many PS3 / HDMI drivers accept 44100/48000 cleanly).
        let rate_candidates = [want_rate, 44_100, 48_000, 22_050, rate_iv.min];
        let mut rate_ok = false;
        for candidate in rate_candidates {
            if candidate < rate_iv.min || candidate > rate_iv.max {
                continue;
            }
            let mut trial = params;
            trial.intervals[HW_PARAM_RATE] = SndInterval::exact(candidate);
            trial.rmask = u32::MAX;
            if Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut trial).is_ok() {
                params = trial;
                rate_ok = true;
                break;
            }
        }
        if !rate_ok {
            params.intervals[HW_PARAM_RATE] = SndInterval::range(rate_iv.min, rate_iv.max);
        }

        // 3. Request ~23 ms periods and ~92 ms total ring buffer (clamped to hardware limits).
        let p_iv = params.intervals[HW_PARAM_PERIOD_SIZE];
        let target_period = 1024u32.clamp(p_iv.min.max(64), p_iv.max.max(64));
        let mut trial = params;
        trial.intervals[HW_PARAM_PERIOD_SIZE] = SndInterval::range(
            (target_period / 2).max(p_iv.min),
            (target_period * 2).min(p_iv.max),
        );
        trial.rmask = u32::MAX;
        if Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut trial).is_ok() {
            params = trial;
        }

        let b_iv = params.intervals[HW_PARAM_BUFFER_SIZE];
        let target_buf = target_period
            .saturating_mul(4)
            .clamp(b_iv.min.max(256), b_iv.max.max(256));
        let mut trial_buf = params;
        trial_buf.intervals[HW_PARAM_BUFFER_SIZE] = SndInterval::range(
            (target_buf / 2).max(b_iv.min),
            (target_buf * 2).min(b_iv.max),
        );
        trial_buf.rmask = u32::MAX;
        if Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut trial_buf).is_ok() {
            params = trial_buf;
        }

        // 4. Commit HW_PARAMS.
        params.rmask = u32::MAX;
        Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &mut params)?;

        let actual_rate = params.intervals[HW_PARAM_RATE].min.max(8000);
        let actual_channels = u16::try_from(params.intervals[HW_PARAM_CHANNELS].min).unwrap_or(2);
        let period_frames = usize::try_from(params.intervals[HW_PARAM_PERIOD_SIZE].min)
            .unwrap_or(1024)
            .clamp(64, 8192);
        let buffer_frames = usize::try_from(params.intervals[HW_PARAM_BUFFER_SIZE].min)
            .unwrap_or(period_frames * 4)
            .max(period_frames);

        // 5. Commit SW_PARAMS.
        let mut sw = SndPcmSwParams {
            tstamp_mode: 0,
            period_step: 1,
            sleep_min: 0,
            _pad0: 0,
            avail_min: period_frames,
            xfer_align: 1,
            start_threshold: period_frames,
            stop_threshold: buffer_frames,
            silence_threshold: 0,
            silence_size: 0,
            boundary: 0,
            proto: 0,
            tstamp_type: 0,
            reserved: [0; 56],
        };
        // SAFETY: `fd` is a live ALSA PCM descriptor and `sw` matches `struct snd_pcm_sw_params`.
        let rc_sw = unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_SW_PARAMS), &mut sw) };
        if rc_sw < 0 {
            return Err(io::Error::last_os_error());
        }

        // 6. Prepare PCM state machine.
        // SAFETY: `SNDRV_PCM_IOCTL_PREPARE` takes no argument pointer.
        let rc_prep = unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_PREPARE)) };
        if rc_prep < 0 {
            return Err(io::Error::last_os_error());
        }

        Ok((actual_rate, actual_channels, period_frames))
    }

    /// Writes interleaved native-endian `i16` samples to the ALSA PCM device, encoding into the
    /// negotiated `S16_BE` or `S16_LE` wire format and automatically recovering from XRUNs.
    pub(crate) fn write_i16_interleaved(&mut self, samples: &[i16]) -> io::Result<usize> {
        let ch = usize::from(self.channels.max(1));
        let total_frames = samples.len() / ch;
        if total_frames == 0 {
            return Ok(0);
        }

        let needed_bytes = total_frames * ch * 2;
        if self.scratch_bytes.len() < needed_bytes {
            self.scratch_bytes.resize(needed_bytes, 0);
        }
        let (dst_chunks, _) = self.scratch_bytes.as_chunks_mut::<2>();
        for (dst, &sample) in dst_chunks
            .iter_mut()
            .zip(samples.iter().take(total_frames * ch))
        {
            *dst = if self.hardware_big_endian {
                sample.to_be_bytes()
            } else {
                sample.to_le_bytes()
            };
        }

        let fd = self.file.as_raw_fd();
        let mut written_frames = 0usize;
        while written_frames < total_frames {
            let byte_off = written_frames * ch * 2;
            let Some(slice) = self.scratch_bytes.get(byte_off..) else {
                break;
            };
            let mut xfer = SndXferi {
                result: 0,
                buf: slice.as_ptr(),
                frames: total_frames - written_frames,
            };
            // SAFETY: `xfer.buf` points to at least `xfer.frames * ch * 2` initialized bytes.
            let rc =
                unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_WRITEI_FRAMES), &mut xfer) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EPIPE | libc::ESTRPIPE) => {
                        // Underrun / suspend recovery: re-prepare and retry.
                        // SAFETY: `SNDRV_PCM_IOCTL_PREPARE` takes no argument.
                        let _ = unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_PREPARE)) };
                        continue;
                    }
                    Some(libc::EINTR) => continue,
                    _ => return Err(err),
                }
            }
            if xfer.result <= 0 {
                break;
            }
            written_frames += usize::try_from(xfer.result).unwrap_or(0);
        }
        Ok(written_frames)
    }
}

impl Drop for AlsaIoctlPcm {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        // SAFETY: `SNDRV_PCM_IOCTL_DROP` stops playback cleanly before closing `fd`.
        let _ = unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_DROP)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alsa_ioctl_abi_constants_and_param_builders() {
        let mut params = SndPcmHwParams::any();
        params.masks[HW_PARAM_ACCESS] = SndMask::single(SNDRV_PCM_ACCESS_RW_INTERLEAVED);
        params.masks[HW_PARAM_FORMAT] = SndMask::single(SNDRV_PCM_FORMAT_S16_BE);
        params.intervals[HW_PARAM_RATE] = SndInterval::exact(44_100);
        params.intervals[HW_PARAM_CHANNELS] = SndInterval::exact(2);

        assert_eq!(params.masks[HW_PARAM_ACCESS].bits[0], 1 << 3);
        assert_eq!(params.masks[HW_PARAM_FORMAT].bits[0], 1 << 3);
        assert_eq!(params.intervals[HW_PARAM_RATE].min, 44_100);
        assert_eq!(params.intervals[HW_PARAM_RATE].max, 44_100);
        assert_eq!(params.intervals[HW_PARAM_CHANNELS].min, 2);

        for req in [
            SNDRV_PCM_IOCTL_HW_REFINE,
            SNDRV_PCM_IOCTL_HW_PARAMS,
            SNDRV_PCM_IOCTL_SW_PARAMS,
            SNDRV_PCM_IOCTL_PREPARE,
            SNDRV_PCM_IOCTL_DROP,
            SNDRV_PCM_IOCTL_WRITEI_FRAMES,
        ] {
            let converted = ioctl_req(req);
            assert_ne!(converted, 0);
            #[cfg(target_env = "musl")]
            assert_eq!(converted.cast_unsigned(), req);
            #[cfg(not(target_env = "musl"))]
            assert_eq!(converted, libc::c_ulong::from(req));
        }

        #[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
        {
            assert_eq!(SNDRV_PCM_IOCTL_PREPARE, 0x2000_4140);
            assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x8018_4150);
        }
        #[cfg(not(any(target_arch = "powerpc", target_arch = "powerpc64")))]
        {
            assert_eq!(SNDRV_PCM_IOCTL_PREPARE, 0x0000_4140);
            assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x4018_4150);
        }
    }
}
