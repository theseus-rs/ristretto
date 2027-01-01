//! Pure-Rust Linux OSS (`/dev/dsp`) PCM playback fallback backend.
//!
//! Speaks standard `<linux/soundcard.h>` `SNDCTL_DSP_*` ioctls with architecture-aware `_SIO` /
//! `_SIOWR` encodings (including MIPS/PowerPC BSD-style `_IOC` direction bits and SPARC's
//! `SIOC_VOID`/`SIOC_INOUT` fallback), providing audio playback on PS2 Linux kernels exposing OSS
//! `/dev/dsp` (`ps2snd` / ALSA OSS emulation) when `/dev/snd/pcm*` is unavailable.

#![expect(
    unsafe_code,
    reason = "invokes Linux OSS SNDCTL_DSP_* ioctls on owned /dev/dsp file descriptors"
)]

use super::alsa_ioctl::{clear_nonblock, ioctl_req};
#[cfg(not(any(target_arch = "sparc", target_arch = "sparc64")))]
use super::alsa_ioctl::{io, iowr};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const AFMT_S16_LE: libc::c_int = 0x0000_0010;
const AFMT_S16_BE: libc::c_int = 0x0000_0020;

// `<uapi/linux/soundcard.h>` delegates `_SIO`/`_SIOWR` to `<asm/ioctl.h>` `_IO`/`_IOWR`
// everywhere on Linux except SPARC (`!defined(sparc) && !defined(__sparc__)`), where it uses
// `SIOC_VOID = 0x0000_0000`, `SIOC_INOUT = 0x6000_0000`, and a 13-bit size mask (`0x1fff`).
#[cfg(any(test, target_arch = "sparc", target_arch = "sparc64"))]
const fn sparc_sio(ty: u8, nr: u8) -> u32 {
    ((ty as u32) << 8) | (nr as u32)
}

#[cfg(any(test, target_arch = "sparc", target_arch = "sparc64"))]
#[expect(
    clippy::cast_possible_truncation,
    reason = "size is statically asserted <= SIOCPARM_MASK (0x1fff)"
)]
const fn sparc_siowr<T>(ty: u8, nr: u8) -> u32 {
    const SIOCPARM_MASK: usize = 0x1fff;
    const SIOC_INOUT: u32 = 0x6000_0000;
    let size = size_of::<T>();
    assert!(size <= SIOCPARM_MASK);
    SIOC_INOUT | ((size as u32) << 16) | ((ty as u32) << 8) | (nr as u32)
}

#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
const fn sio(ty: u8, nr: u8) -> u32 {
    sparc_sio(ty, nr)
}

#[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
const fn siowr<T>(ty: u8, nr: u8) -> u32 {
    sparc_siowr::<T>(ty, nr)
}

#[cfg(not(any(target_arch = "sparc", target_arch = "sparc64")))]
const fn sio(ty: u8, nr: u8) -> u32 {
    io(ty, nr)
}

#[cfg(not(any(target_arch = "sparc", target_arch = "sparc64")))]
const fn siowr<T>(ty: u8, nr: u8) -> u32 {
    iowr::<T>(ty, nr)
}

const SNDCTL_DSP_RESET: u32 = sio(b'P', 0);
const SNDCTL_DSP_SPEED: u32 = siowr::<libc::c_int>(b'P', 2);
const SNDCTL_DSP_GETBLKSIZE: u32 = siowr::<libc::c_int>(b'P', 4);
const SNDCTL_DSP_SETFMT: u32 = siowr::<libc::c_int>(b'P', 5);
const SNDCTL_DSP_CHANNELS: u32 = siowr::<libc::c_int>(b'P', 6);
const SNDCTL_DSP_SETFRAGMENT: u32 = siowr::<libc::c_int>(b'P', 10);

const DEFAULT_PERIOD_FRAMES: usize = 1024;
const MAX_OSS_CHANNELS: u16 = 32;
const MIN_OSS_SAMPLE_RATE: u32 = 1_000;
const MAX_OSS_SAMPLE_RATE: u32 = 384_000;
/// Maximum `EINTR` retries per `write_i16_interleaved` call.
const MAX_EINTR_RETRIES: u32 = 8;

#[inline]
fn validate_oss_channels(ch: libc::c_int) -> Option<u16> {
    let ch = u16::try_from(ch).ok()?;
    (1..=MAX_OSS_CHANNELS).contains(&ch).then_some(ch)
}

#[inline]
fn validate_oss_sample_rate(rate: libc::c_int) -> Option<u32> {
    let rate = u32::try_from(rate).ok()?;
    (MIN_OSS_SAMPLE_RATE..=MAX_OSS_SAMPLE_RATE)
        .contains(&rate)
        .then_some(rate)
}

#[inline]
fn period_frames_from_blksize(blksize: libc::c_int, channels: u16) -> usize {
    let frame_bytes = usize::from(channels.max(1)) * 2;
    usize::try_from(blksize)
        .ok()
        .map(|bytes| bytes / frame_bytes)
        .filter(|&frames| frames > 0)
        .unwrap_or(DEFAULT_PERIOD_FRAMES)
        .clamp(64, 8192)
}

/// Active Linux OSS `/dev/dsp` playback stream.
pub(crate) struct OssIoctlPcm {
    file: File,
    pub sample_rate: u32,
    pub channels: u16,
    pub period_frames: usize,
    pub hardware_big_endian: bool,
    scratch_bytes: Vec<u8>,
}

impl OssIoctlPcm {
    /// Opens `/dev/dsp` (or `RISTRETTO_OSS_DEV`) and negotiates 16-bit interleaved PCM.
    pub(crate) fn open(preferred_rate: u32, preferred_channels: u16) -> io::Result<Self> {
        let mut candidates = Vec::new();
        if let Ok(explicit) = std::env::var("RISTRETTO_OSS_DEV") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                candidates.push(trimmed.to_owned());
            }
        }
        candidates.extend(["/dev/dsp".to_owned(), "/dev/dsp0".to_owned()]);

        let mut last_err = io::Error::new(io::ErrorKind::NotFound, "no OSS /dev/dsp device found");
        for path in candidates {
            match Self::open_path(Path::new(&path), preferred_rate, preferred_channels) {
                Ok(pcm) => return Ok(pcm),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    fn open_path(path: &Path, preferred_rate: u32, preferred_channels: u16) -> io::Result<Self> {
        // Open with `O_NONBLOCK` so a busy `/dev/dsp` fails immediately with `EBUSY`/`EAGAIN`
        // instead of deadlocking `DirectAudioDevice.nOpen`, then restore blocking writes so PCM
        // output paces at hardware playback rate.
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let fd = file.as_raw_fd();
        clear_nonblock(fd)?;

        // Hint 4 x 4 KiB fragments for low-latency game audio (ignore if driver rejects).
        let mut frag: libc::c_int = (4 << 16) | 0x0c;
        // SAFETY: `fd` is an open OSS descriptor and `frag` is a valid `c_int`.
        let _ = unsafe { libc::ioctl(fd, ioctl_req(SNDCTL_DSP_SETFRAGMENT), &mut frag) };

        let hardware_big_endian = Self::negotiate_format(fd)?;
        let channels = Self::negotiate_channels(fd, preferred_channels)?;
        let sample_rate = Self::negotiate_sample_rate(fd, preferred_rate)?;

        let mut blksize: libc::c_int = 0;
        // SAFETY: `fd` is an open OSS descriptor and `blksize` is a valid `c_int`.
        let period_frames =
            if unsafe { libc::ioctl(fd, ioctl_req(SNDCTL_DSP_GETBLKSIZE), &mut blksize) } == 0 {
                period_frames_from_blksize(blksize, channels)
            } else {
                DEFAULT_PERIOD_FRAMES
            };
        let scratch_bytes = vec![0u8; period_frames * usize::from(channels) * 2];

        Ok(Self {
            file,
            sample_rate,
            channels,
            period_frames,
            hardware_big_endian,
            scratch_bytes,
        })
    }

    fn negotiate_format(fd: libc::c_int) -> io::Result<bool> {
        let formats = if cfg!(target_endian = "big") {
            [AFMT_S16_BE, AFMT_S16_LE]
        } else {
            [AFMT_S16_LE, AFMT_S16_BE]
        };

        for req_fmt in formats {
            let mut fmt = req_fmt;
            // SAFETY: `fd` is an open OSS descriptor and `fmt` is a valid `c_int`.
            if unsafe { libc::ioctl(fd, ioctl_req(SNDCTL_DSP_SETFMT), &mut fmt) } == 0 {
                match fmt {
                    AFMT_S16_BE => return Ok(true),
                    AFMT_S16_LE => return Ok(false),
                    _ => {}
                }
            }
        }
        Err(io::Error::other(
            "OSS device does not support 16-bit signed PCM",
        ))
    }

    fn negotiate_channels(fd: libc::c_int, preferred_channels: u16) -> io::Result<u16> {
        let want_ch = preferred_channels.clamp(1, MAX_OSS_CHANNELS);
        let candidates = [want_ch, 2, 1];
        let mut last_err = io::Error::other("OSS channel negotiation failed");

        for (idx, &candidate) in candidates.iter().enumerate() {
            if candidates
                .get(..idx)
                .is_some_and(|prev| prev.contains(&candidate))
            {
                continue;
            }
            let mut ch = libc::c_int::from(candidate);
            // SAFETY: `fd` is an open OSS descriptor and `ch` is a valid `c_int`.
            let rc = unsafe { libc::ioctl(fd, ioctl_req(SNDCTL_DSP_CHANNELS), &mut ch) };
            if rc < 0 {
                last_err = io::Error::last_os_error();
                continue;
            }
            if let Some(actual) = validate_oss_channels(ch) {
                return Ok(actual);
            }
            last_err = io::Error::other("OSS device returned invalid channel count");
        }
        Err(last_err)
    }

    fn negotiate_sample_rate(fd: libc::c_int, preferred_rate: u32) -> io::Result<u32> {
        let want_rate = if preferred_rate == 0 {
            44_100
        } else {
            preferred_rate.clamp(8_000, 192_000)
        };
        let candidates = [want_rate, 48_000, 44_100, 22_050];
        let mut last_err = io::Error::other("OSS sample rate negotiation failed");

        for (idx, &candidate) in candidates.iter().enumerate() {
            if candidates
                .get(..idx)
                .is_some_and(|prev| prev.contains(&candidate))
            {
                continue;
            }
            let Ok(mut rate) = libc::c_int::try_from(candidate) else {
                continue;
            };
            // SAFETY: `fd` is an open OSS descriptor and `rate` is a valid `c_int`.
            let rc = unsafe { libc::ioctl(fd, ioctl_req(SNDCTL_DSP_SPEED), &mut rate) };
            if rc < 0 {
                last_err = io::Error::last_os_error();
                continue;
            }
            if let Some(actual) = validate_oss_sample_rate(rate) {
                return Ok(actual);
            }
            last_err = io::Error::other("OSS device returned invalid sample rate");
        }
        Err(last_err)
    }

    /// Stops playback immediately, discarding any kernel-buffered audio while preserving
    /// negotiated format, channels, and sample rate for subsequent writes.
    pub(crate) fn reset(&self) -> io::Result<()> {
        let fd = self.file.as_raw_fd();
        // SAFETY: `SNDCTL_DSP_RESET` takes no pointer argument.
        let rc = unsafe { libc::ioctl(fd, ioctl_req(SNDCTL_DSP_RESET)) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Writes interleaved native-endian `i16` samples to `/dev/dsp`, encoding into the negotiated
    /// `AFMT_S16_BE` or `AFMT_S16_LE` wire format and handling partial writes and bounded `EINTR`.
    pub(crate) fn write_i16_interleaved(&mut self, samples: &[i16]) -> io::Result<usize> {
        let ch = usize::from(self.channels.max(1));
        let frame_bytes = ch * 2;
        let total_frames = samples.len() / ch;
        if total_frames == 0 {
            return Ok(0);
        }
        let needed_bytes = total_frames
            .checked_mul(frame_bytes)
            .ok_or_else(|| io::Error::other("OSS PCM write size overflow"))?;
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

        let mut written_bytes = 0usize;
        let mut eintr_retries = 0u32;
        while written_bytes < needed_bytes {
            let Some(remaining) = self.scratch_bytes.get(written_bytes..needed_bytes) else {
                break;
            };
            match self.file.write(remaining) {
                Ok(0) => {
                    if !written_bytes.is_multiple_of(frame_bytes) {
                        let _ = self.reset();
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "OSS device accepted zero bytes",
                    ));
                }
                Ok(n) => {
                    written_bytes += n.min(remaining.len());
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                    if eintr_retries >= MAX_EINTR_RETRIES {
                        if !written_bytes.is_multiple_of(frame_bytes) {
                            let _ = self.reset();
                        }
                        return Err(err);
                    }
                    eintr_retries += 1;
                }
                Err(err) => {
                    if !written_bytes.is_multiple_of(frame_bytes) {
                        let _ = self.reset();
                    }
                    return Err(err);
                }
            }
        }
        Ok(total_frames)
    }
}

impl Drop for OssIoctlPcm {
    fn drop(&mut self) {
        let _ = self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    #[test]
    fn test_oss_ioctl_constants() {
        // Verify SPARC `<uapi/linux/soundcard.h>` `_SIO`/`_SIOWR` fallback encodings on all hosts.
        assert_eq!(sparc_sio(b'P', 0), 0x0000_5000);
        assert_eq!(sparc_siowr::<libc::c_int>(b'P', 2), 0x6004_5002);
        assert_eq!(sparc_siowr::<libc::c_int>(b'P', 4), 0x6004_5004);
        assert_eq!(sparc_siowr::<libc::c_int>(b'P', 5), 0x6004_5005);
        assert_eq!(sparc_siowr::<libc::c_int>(b'P', 6), 0x6004_5006);
        assert_eq!(sparc_siowr::<libc::c_int>(b'P', 10), 0x6004_500a);

        #[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
        {
            assert_eq!(SNDCTL_DSP_RESET, 0x0000_5000);
            assert_eq!(SNDCTL_DSP_SPEED, 0x6004_5002);
            assert_eq!(SNDCTL_DSP_GETBLKSIZE, 0x6004_5004);
            assert_eq!(SNDCTL_DSP_SETFMT, 0x6004_5005);
            assert_eq!(SNDCTL_DSP_CHANNELS, 0x6004_5006);
            assert_eq!(SNDCTL_DSP_SETFRAGMENT, 0x6004_500a);
        }

        #[cfg(not(any(target_arch = "sparc", target_arch = "sparc64")))]
        {
            assert_eq!(SNDCTL_DSP_SPEED, 0xc004_5002);
            assert_eq!(SNDCTL_DSP_GETBLKSIZE, 0xc004_5004);
            assert_eq!(SNDCTL_DSP_SETFMT, 0xc004_5005);
            assert_eq!(SNDCTL_DSP_CHANNELS, 0xc004_5006);
            assert_eq!(SNDCTL_DSP_SETFRAGMENT, 0xc004_500a);

            #[cfg(any(
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "mips32r6",
                target_arch = "mips64r6",
            ))]
            assert_eq!(SNDCTL_DSP_RESET, 0x2000_5000);
            #[cfg(not(any(
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "mips32r6",
                target_arch = "mips64r6",
            )))]
            assert_eq!(SNDCTL_DSP_RESET, 0x0000_5000);
        }

        for req in [
            SNDCTL_DSP_RESET,
            SNDCTL_DSP_SPEED,
            SNDCTL_DSP_GETBLKSIZE,
            SNDCTL_DSP_SETFMT,
            SNDCTL_DSP_CHANNELS,
            SNDCTL_DSP_SETFRAGMENT,
        ] {
            let converted = ioctl_req(req);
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
    }

    #[test]
    fn test_oss_parameter_validation_and_period_frames() {
        assert_eq!(validate_oss_channels(-1), None);
        assert_eq!(validate_oss_channels(0), None);
        assert_eq!(validate_oss_channels(1), Some(1));
        assert_eq!(validate_oss_channels(2), Some(2));
        assert_eq!(validate_oss_channels(6), Some(6));
        assert_eq!(validate_oss_channels(i32::from(MAX_OSS_CHANNELS) + 1), None);

        assert_eq!(validate_oss_sample_rate(-44_100), None);
        assert_eq!(validate_oss_sample_rate(0), None);
        assert_eq!(validate_oss_sample_rate(500), None);
        assert_eq!(validate_oss_sample_rate(4_000), Some(4_000));
        assert_eq!(validate_oss_sample_rate(22_050), Some(22_050));
        assert_eq!(validate_oss_sample_rate(48_000), Some(48_000));
        assert_eq!(validate_oss_sample_rate(192_000), Some(192_000));
        assert_eq!(validate_oss_sample_rate(1_000_000), None);

        assert_eq!(period_frames_from_blksize(-1, 2), DEFAULT_PERIOD_FRAMES);
        assert_eq!(period_frames_from_blksize(0, 2), DEFAULT_PERIOD_FRAMES);
        assert_eq!(period_frames_from_blksize(4096, 2), 1024);
        assert_eq!(period_frames_from_blksize(4096, 1), 2048);
        assert_eq!(period_frames_from_blksize(128, 2), 64);
        assert_eq!(period_frames_from_blksize(1_000_000, 2), 8192);
    }

    #[test]
    fn test_oss_open_path_rejects_non_dsp_devices() {
        let err = OssIoctlPcm::open_path(Path::new("/dev/null"), 22_050, 2)
            .err()
            .expect("/dev/null must fail OSS ioctl negotiation");
        assert_eq!(err.kind(), io::ErrorKind::Other);

        let missing = OssIoctlPcm::open_path(Path::new("/nonexistent/ristretto_dsp"), 22_050, 2)
            .err()
            .expect("missing device path must fail");
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn test_oss_write_i16_interleaved_endianness_and_frame_alignment() {
        let mut fds = [-1 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element `c_int` array for `libc::pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `pipe` succeeded and returned two owned descriptors.
        let mut reader = unsafe { File::from_raw_fd(fds[0]) };
        // SAFETY: `pipe` succeeded and returned two owned descriptors.
        let writer = unsafe { File::from_raw_fd(fds[1]) };

        let mut pcm = OssIoctlPcm {
            file: writer,
            sample_rate: 22_050,
            channels: 2,
            period_frames: 4,
            hardware_big_endian: false,
            scratch_bytes: vec![0u8; 4],
        };

        // 5 samples on a stereo stream -> 2 full frames (4 samples), trailing partial frame ignored.
        let little_endian_frames = pcm
            .write_i16_interleaved(&[0x1234, -0x0102, 0x5678, 0x0001, 0x7fff])
            .expect("write LE frames");
        assert_eq!(little_endian_frames, 2);

        pcm.hardware_big_endian = true;
        let big_endian_frames = pcm
            .write_i16_interleaved(&[0x1234, -0x0102])
            .expect("write BE frame");
        assert_eq!(big_endian_frames, 1);

        // Fewer samples than a single frame writes nothing.
        assert_eq!(pcm.write_i16_interleaved(&[0x1111]).expect("empty"), 0);

        drop(pcm);

        let mut out = Vec::new();
        io::copy(&mut reader, &mut out).expect("read pipe");
        let mut expected = Vec::new();
        for s in [0x1234i16, -0x0102, 0x5678, 0x0001] {
            expected.extend_from_slice(&s.to_le_bytes());
        }
        for s in [0x1234i16, -0x0102] {
            expected.extend_from_slice(&s.to_be_bytes());
        }
        assert_eq!(out, expected);
    }
}
