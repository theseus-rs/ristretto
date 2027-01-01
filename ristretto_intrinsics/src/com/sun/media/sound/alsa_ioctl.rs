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
use std::os::unix::fs::OpenOptionsExt;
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

// Linux `_IOC` bit layout. PowerPC, MIPS, and SPARC override `<asm-generic/ioctl.h>` with
// BSD-style 13-bit size and 3-bit direction fields (`_IOC_DIRSHIFT = 29`).
const IOC_NRSHIFT: u32 = 0;
const IOC_TYPESHIFT: u32 = 8;
const IOC_SIZESHIFT: u32 = 16;

#[cfg(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6",
    target_arch = "sparc",
    target_arch = "sparc64",
))]
mod ioc_bits {
    pub(super) const DIRSHIFT: u32 = 29;
    pub(super) const SIZE_MASK: u32 = (1 << 13) - 1;
    pub(super) const NONE: u32 = 1;
    pub(super) const READ: u32 = 2;
    pub(super) const WRITE: u32 = 4;
}

#[cfg(not(any(
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "mips32r6",
    target_arch = "mips64r6",
    target_arch = "sparc",
    target_arch = "sparc64",
)))]
mod ioc_bits {
    pub(super) const DIRSHIFT: u32 = 30;
    pub(super) const SIZE_MASK: u32 = (1 << 14) - 1;
    pub(super) const NONE: u32 = 0;
    pub(super) const WRITE: u32 = 1;
    pub(super) const READ: u32 = 2;
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "size is statically asserted <= SIZE_MASK"
)]
const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    assert!(size <= ioc_bits::SIZE_MASK as usize);
    (dir << ioc_bits::DIRSHIFT)
        | ((size as u32) << IOC_SIZESHIFT)
        | ((ty as u32) << IOC_TYPESHIFT)
        | ((nr as u32) << IOC_NRSHIFT)
}

pub(super) const fn io(ty: u8, nr: u8) -> u32 {
    ioc(ioc_bits::NONE, ty, nr, 0)
}

const fn iow<T>(ty: u8, nr: u8) -> u32 {
    ioc(ioc_bits::WRITE, ty, nr, size_of::<T>())
}

pub(super) const fn iowr<T>(ty: u8, nr: u8) -> u32 {
    ioc(ioc_bits::READ | ioc_bits::WRITE, ty, nr, size_of::<T>())
}

const SNDRV_PCM_IOCTL_HW_REFINE: u32 = iowr::<SndPcmHwParams>(b'A', 0x10);
const SNDRV_PCM_IOCTL_HW_PARAMS: u32 = iowr::<SndPcmHwParams>(b'A', 0x11);
const SNDRV_PCM_IOCTL_SW_PARAMS: u32 = iowr::<SndPcmSwParams>(b'A', 0x13);
const SNDRV_PCM_IOCTL_PREPARE: u32 = io(b'A', 0x40);
const SNDRV_PCM_IOCTL_DROP: u32 = io(b'A', 0x43);
const SNDRV_PCM_IOCTL_WRITEI_FRAMES: u32 = iow::<SndXferi>(b'A', 0x50);

/// Maximum consecutive `EPIPE`/`ESTRPIPE` recovery attempts per `write_i16_interleaved` call.
const MAX_RECOVERY_RETRIES: u32 = 3;
/// Maximum consecutive `EINTR` retries per `write_i16_interleaved` call.
const MAX_EINTR_RETRIES: u32 = 8;

/// Converts a 32-bit Linux kernel `ioctl` request code into `libc::Ioctl` preserving all 32 bits.
///
/// Linux `glibc`/`uclibc` defines `libc::Ioctl` as `c_ulong`, whereas `musl` and `ohos` define it
/// as `c_int`. High-bit ioctls (`0x8000_0000`..=`0xffff_ffff`) must preserve their bit pattern on
/// signed-`Ioctl` targets rather than failing signed range conversion.
#[cfg(any(target_env = "musl", target_env = "ohos"))]
#[inline]
pub(super) const fn ioctl_req(req: u32) -> libc::Ioctl {
    req.cast_signed()
}

#[cfg(all(
    not(any(target_env = "musl", target_env = "ohos")),
    target_pointer_width = "32"
))]
#[inline]
pub(super) const fn ioctl_req(req: u32) -> libc::Ioctl {
    req
}

#[cfg(all(
    not(any(target_env = "musl", target_env = "ohos")),
    target_pointer_width = "64"
))]
#[inline]
pub(super) fn ioctl_req(req: u32) -> libc::Ioctl {
    libc::c_ulong::from(req)
}

#[cfg(target_pointer_width = "32")]
#[inline]
const fn usize_to_ulong(value: usize) -> libc::c_ulong {
    const {
        assert!(size_of::<usize>() == size_of::<libc::c_ulong>());
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "target_pointer_width is 32 so usize and libc::c_ulong are both 32-bit"
    )]
    {
        value as libc::c_ulong
    }
}

#[cfg(target_pointer_width = "64")]
#[inline]
const fn usize_to_ulong(value: usize) -> libc::c_ulong {
    const {
        assert!(size_of::<usize>() == size_of::<libc::c_ulong>());
    }
    value as libc::c_ulong
}

#[inline]
fn clamp_to_interval(value: u32, interval: SndInterval, floor: u32) -> u32 {
    let lo = interval.min.max(floor);
    let hi = interval.max.max(lo);
    value.clamp(lo, hi)
}

pub(super) fn clear_nonblock(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: `fd` is a live open file descriptor; `F_GETFL` takes no additional arguments.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if (flags & libc::O_NONBLOCK) != 0 {
        // SAFETY: `fd` is a live open file descriptor and we preserve all flags except `O_NONBLOCK`.
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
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
    // `<sound/asound.h>` declares `openmin:1, openmax:1, integer:1, empty:1` inside a 32-bit
    // `unsigned int` C bitfield, which packs MSB-first on big-endian Linux (`powerpc64` PS3
    // `snd_ps3`, `s390x`, `sparc64`, BE `mips`) and LSB-first on little-endian Linux.
    #[cfg(target_endian = "big")]
    const INTEGER_FLAG: u32 = 1 << 29;
    #[cfg(target_endian = "little")]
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

/// `struct snd_pcm_hw_params` (608 bytes on 64-bit Linux, 604 bytes on 32-bit Linux).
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
    fifo_size: libc::c_ulong,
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

/// `struct snd_pcm_sw_params` (136 bytes on 64-bit Linux, 104 bytes on 32-bit Linux).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndPcmSwParams {
    tstamp_mode: libc::c_int,
    period_step: u32,
    sleep_min: u32,
    #[cfg(target_pointer_width = "64")]
    _pad0: u32,
    avail_min: libc::c_ulong,
    xfer_align: libc::c_ulong,
    start_threshold: libc::c_ulong,
    stop_threshold: libc::c_ulong,
    silence_threshold: libc::c_ulong,
    silence_size: libc::c_ulong,
    boundary: libc::c_ulong,
    proto: u32,
    tstamp_type: u32,
    reserved: [u8; 56],
}

/// `struct snd_xferi` (24 bytes on 64-bit Linux, 12 bytes on 32-bit Linux).
#[derive(Clone, Copy, Debug)]
#[repr(C)]
struct SndXferi {
    result: libc::c_long,
    buf: *const u8,
    frames: libc::c_ulong,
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
    assert!(std::mem::offset_of!(SndPcmHwParams, fifo_size) == 536);
    assert!(std::mem::offset_of!(SndPcmSwParams, avail_min) == 16);
    assert!(std::mem::offset_of!(SndPcmSwParams, proto) == 72);
    assert!(std::mem::offset_of!(SndPcmSwParams, reserved) == 80);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<SndMask>() == 32);
    assert!(size_of::<SndInterval>() == 12);
    assert!(size_of::<SndPcmHwParams>() == 604);
    assert!(size_of::<SndPcmSwParams>() == 104);
    assert!(size_of::<SndXferi>() == 12);
    assert!(std::mem::offset_of!(SndPcmHwParams, masks) == 4);
    assert!(std::mem::offset_of!(SndPcmHwParams, intervals) == 260);
    assert!(std::mem::offset_of!(SndPcmHwParams, rmask) == 512);
    assert!(std::mem::offset_of!(SndPcmHwParams, info) == 520);
    assert!(std::mem::offset_of!(SndPcmHwParams, fifo_size) == 536);
    assert!(std::mem::offset_of!(SndPcmSwParams, avail_min) == 12);
    assert!(std::mem::offset_of!(SndPcmSwParams, proto) == 40);
    assert!(std::mem::offset_of!(SndPcmSwParams, reserved) == 48);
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
        if let Ok(explicit) = std::env::var("RISTRETTO_ALSA_DEV") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                candidates.push(trimmed.to_owned());
            }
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
        // Open with `O_NONBLOCK` so busy PCM devices (PipeWire/PulseAudio or another active line
        // on single-substream hardware such as PS3 `snd_ps3`) fail immediately with `EAGAIN`
        // rather than blocking indefinitely inside kernel `snd_pcm_open`.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let fd = file.as_raw_fd();
        // Switch back to blocking I/O once the substream is acquired (matching `alsa-lib`'s
        // `snd_pcm_hw_open_fd`) so `SNDRV_PCM_IOCTL_WRITEI_FRAMES` paces at hardware playback rate.
        clear_nonblock(fd)?;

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

    fn refine_interval_candidates(
        fd: libc::c_int,
        params: &mut SndPcmHwParams,
        param_idx: usize,
        candidates: &[u32],
    ) {
        let Some(&iv) = params.intervals.get(param_idx) else {
            return;
        };
        for &candidate in candidates {
            if candidate < iv.min || candidate > iv.max {
                continue;
            }
            let mut trial = *params;
            if let Some(slot) = trial.intervals.get_mut(param_idx) {
                *slot = SndInterval::exact(candidate);
            }
            trial.rmask = u32::MAX;
            if Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut trial).is_ok() {
                *params = trial;
                return;
            }
        }
        if iv.min <= iv.max
            && let Some(slot) = params.intervals.get_mut(param_idx)
        {
            *slot = SndInterval::range(iv.min, iv.max);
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

        // 2. Clamp channels and sample rate into hardware-supported intervals using trial copies
        // so drivers with discrete channel sets (e.g. `{2, 6, 8}`) or discrete rates still succeed.
        let ch_iv = params.intervals[HW_PARAM_CHANNELS];
        let want_ch = clamp_to_interval(u32::from(preferred_channels.max(1)), ch_iv, 1);
        Self::refine_interval_candidates(
            fd,
            &mut params,
            HW_PARAM_CHANNELS,
            &[want_ch, 2, 1, ch_iv.min.max(1)],
        );

        let rate_iv = params.intervals[HW_PARAM_RATE];
        let want_rate = clamp_to_interval(preferred_rate.max(8000), rate_iv, 8000);
        // Pick nearest supported rate (many PS3 / HDMI drivers accept 44100/48000 cleanly).
        Self::refine_interval_candidates(
            fd,
            &mut params,
            HW_PARAM_RATE,
            &[want_rate, 44_100, 48_000, 22_050, rate_iv.min],
        );

        // 3. Request ~23 ms periods and ~92 ms total ring buffer (clamped to hardware limits).
        let p_iv = params.intervals[HW_PARAM_PERIOD_SIZE];
        let target_period = clamp_to_interval(1024, p_iv, 64);
        let p_lo = (target_period / 2).max(p_iv.min);
        let p_hi = target_period.saturating_mul(2).min(p_iv.max);
        if p_lo <= p_hi {
            let mut trial = params;
            trial.intervals[HW_PARAM_PERIOD_SIZE] = SndInterval::range(p_lo, p_hi);
            trial.rmask = u32::MAX;
            if Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut trial).is_ok() {
                params = trial;
            }
        }

        let b_iv = params.intervals[HW_PARAM_BUFFER_SIZE];
        let target_buf = clamp_to_interval(target_period.saturating_mul(4), b_iv, 256);
        let b_lo = (target_buf / 2).max(b_iv.min);
        let b_hi = target_buf.saturating_mul(2).min(b_iv.max);
        if b_lo <= b_hi {
            let mut trial_buf = params;
            trial_buf.intervals[HW_PARAM_BUFFER_SIZE] = SndInterval::range(b_lo, b_hi);
            trial_buf.rmask = u32::MAX;
            if Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_REFINE, &mut trial_buf).is_ok() {
                params = trial_buf;
            }
        }

        // 4. Commit HW_PARAMS.
        params.rmask = u32::MAX;
        Self::ioctl_hw(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &mut params)?;

        let actual_rate = params.intervals[HW_PARAM_RATE].min.max(8000);
        let actual_channels = u16::try_from(params.intervals[HW_PARAM_CHANNELS].min)
            .unwrap_or(2)
            .max(1);
        let hw_period_frames = usize::try_from(params.intervals[HW_PARAM_PERIOD_SIZE].min)
            .unwrap_or(1024)
            .max(1);
        let hw_buffer_frames = usize::try_from(params.intervals[HW_PARAM_BUFFER_SIZE].min)
            .unwrap_or_else(|_| hw_period_frames.saturating_mul(4))
            .max(hw_period_frames);

        // 5. Commit SW_PARAMS using the driver's negotiated hardware period/buffer sizes so
        // `start_threshold` never exceeds `runtime->buffer_size` on small-buffer drivers.
        let hw_period_ulong = usize_to_ulong(hw_period_frames);
        let hw_buffer_ulong = usize_to_ulong(hw_buffer_frames);
        let mut sw = SndPcmSwParams {
            tstamp_mode: 0,
            period_step: 1,
            sleep_min: 0,
            #[cfg(target_pointer_width = "64")]
            _pad0: 0,
            avail_min: hw_period_ulong,
            xfer_align: 1,
            start_threshold: usize_to_ulong(hw_period_frames.min(hw_buffer_frames)),
            stop_threshold: hw_buffer_ulong,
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

        // Cap userspace write chunk size independently of hardware SW_PARAMS.
        let write_period_frames = hw_period_frames.min(8192);
        Ok((actual_rate, actual_channels, write_period_frames))
    }

    /// Stops playback immediately, dropping any kernel-buffered audio, and re-prepares the
    /// PCM state machine for subsequent writes.
    pub(crate) fn drop_and_prepare(&self) -> io::Result<()> {
        let fd = self.file.as_raw_fd();
        // SAFETY: `SNDRV_PCM_IOCTL_DROP` and `SNDRV_PCM_IOCTL_PREPARE` take no argument.
        let rc_drop = unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_DROP)) };
        if rc_drop < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `SNDRV_PCM_IOCTL_PREPARE` takes no argument.
        let rc_prep = unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_PREPARE)) };
        if rc_prep < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Writes interleaved native-endian `i16` samples to the ALSA PCM device, encoding into the
    /// negotiated `S16_BE` or `S16_LE` wire format and recovering from bounded XRUNs.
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
        let mut recovery_retries = 0u32;
        let mut eintr_retries = 0u32;
        while written_frames < total_frames {
            let byte_off = written_frames * ch * 2;
            let Some(slice) = self.scratch_bytes.get(byte_off..) else {
                break;
            };
            let remaining = total_frames - written_frames;
            let mut xfer = SndXferi {
                result: 0,
                buf: slice.as_ptr(),
                frames: usize_to_ulong(remaining),
            };
            // SAFETY: `xfer.buf` points to at least `xfer.frames * ch * 2` initialized bytes.
            let rc =
                unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_WRITEI_FRAMES), &mut xfer) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EPIPE | libc::ESTRPIPE) => {
                        if recovery_retries >= MAX_RECOVERY_RETRIES {
                            return Err(err);
                        }
                        recovery_retries += 1;
                        // Underrun / suspend recovery: re-prepare and retry; propagate PREPARE
                        // failure immediately so disconnected/suspended devices cannot spin.
                        // SAFETY: `SNDRV_PCM_IOCTL_PREPARE` takes no argument.
                        let rc_prep =
                            unsafe { libc::ioctl(fd, ioctl_req(SNDRV_PCM_IOCTL_PREPARE)) };
                        if rc_prep < 0 {
                            return Err(io::Error::last_os_error());
                        }
                        continue;
                    }
                    Some(libc::EINTR) => {
                        if eintr_retries >= MAX_EINTR_RETRIES {
                            return Err(err);
                        }
                        eintr_retries += 1;
                        continue;
                    }
                    _ => return Err(err),
                }
            }
            if xfer.result <= 0 {
                break;
            }
            let step = usize::try_from(xfer.result).unwrap_or(0).min(remaining);
            if step == 0 {
                break;
            }
            written_frames += step;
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

        #[cfg(target_endian = "big")]
        assert_eq!(params.intervals[HW_PARAM_RATE].flags, 1 << 29);
        #[cfg(target_endian = "little")]
        assert_eq!(params.intervals[HW_PARAM_RATE].flags, 1 << 2);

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
            #[cfg(any(target_env = "musl", target_env = "ohos"))]
            assert_eq!(converted.cast_unsigned(), req);
            #[cfg(all(
                not(any(target_env = "musl", target_env = "ohos")),
                target_pointer_width = "32"
            ))]
            assert_eq!(converted, req);
            #[cfg(all(
                not(any(target_env = "musl", target_env = "ohos")),
                target_pointer_width = "64"
            ))]
            assert_eq!(converted, libc::c_ulong::from(req));
        }

        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(SNDRV_PCM_IOCTL_HW_REFINE, 0xc260_4110);
            assert_eq!(SNDRV_PCM_IOCTL_HW_PARAMS, 0xc260_4111);
            assert_eq!(SNDRV_PCM_IOCTL_SW_PARAMS, 0xc088_4113);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(SNDRV_PCM_IOCTL_HW_REFINE, 0xc25c_4110);
            assert_eq!(SNDRV_PCM_IOCTL_HW_PARAMS, 0xc25c_4111);
            assert_eq!(SNDRV_PCM_IOCTL_SW_PARAMS, 0xc068_4113);
        }

        #[cfg(any(
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "mips32r6",
            target_arch = "mips64r6",
            target_arch = "sparc",
            target_arch = "sparc64",
        ))]
        {
            assert_eq!(SNDRV_PCM_IOCTL_PREPARE, 0x2000_4140);
            assert_eq!(SNDRV_PCM_IOCTL_DROP, 0x2000_4143);
            #[cfg(target_pointer_width = "64")]
            assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x8018_4150);
            #[cfg(target_pointer_width = "32")]
            assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x800c_4150);
        }
        #[cfg(not(any(
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "mips32r6",
            target_arch = "mips64r6",
            target_arch = "sparc",
            target_arch = "sparc64",
        )))]
        {
            assert_eq!(SNDRV_PCM_IOCTL_PREPARE, 0x0000_4140);
            assert_eq!(SNDRV_PCM_IOCTL_DROP, 0x0000_4143);
            #[cfg(target_pointer_width = "64")]
            assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x4018_4150);
            #[cfg(target_pointer_width = "32")]
            assert_eq!(SNDRV_PCM_IOCTL_WRITEI_FRAMES, 0x400c_4150);
        }
    }

    #[test]
    fn test_clamp_to_interval_handles_inverted_and_floor_bounds() {
        let normal = SndInterval::range(8_000, 48_000);
        assert_eq!(clamp_to_interval(44_100, normal, 8_000), 44_100);
        assert_eq!(clamp_to_interval(96_000, normal, 8_000), 48_000);

        let inverted = SndInterval {
            min: 48_000,
            max: 16_000,
            flags: 0,
        };
        assert_eq!(clamp_to_interval(44_100, inverted, 8_000), 48_000);

        let below_floor = SndInterval::range(16, 32);
        assert_eq!(clamp_to_interval(1024, below_floor, 64), 64);
    }

    #[test]
    fn test_clear_nonblock_clears_o_nonblock_flag() {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/null")
            .expect("open /dev/null with O_NONBLOCK");
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is a valid open descriptor to `/dev/null`.
        let before = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(before >= 0);
        assert_ne!(before & libc::O_NONBLOCK, 0);

        clear_nonblock(fd).expect("clear_nonblock");

        // SAFETY: `fd` is still open and valid.
        let after = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(after >= 0);
        assert_eq!(after & libc::O_NONBLOCK, 0);
    }
}
