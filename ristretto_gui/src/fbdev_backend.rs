//! Direct Linux framebuffer (`/dev/fb0` / PS3 `ps3fb` / PS2 `ps2fb`) [`DisplayBackend`].
//!
//! Provides zero-swizzle 32-bpp `XRGB8888`, PS2 Graphics Synthesizer 32-bpp `ABGR8888` and
//! 16-bpp `RGBA5551`, `RGB565`, `XRGB1555`, and arbitrary 16/24/32-bpp pixel-format conversion
//! via `FBIOGET_VSCREENINFO`/`FBIOGET_FSCREENINFO` (with optional `RISTRETTO_FBDEV_FORMAT`
//! override), `PowerPC64` VMX/AltiVec 2× scaling, opt-in PS2 R5900 128-bit MMI SIMD row blitting,
//! and integrated Linux `evdev` keyboard + `DualShock` 2/3 / USB gamepad input.

use crate::evdev_input::EvdevReader;
use crate::virtual_backend::VirtualDisplayBackend;
use parking_lot::Mutex;
use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    FileDialogRequest, JsBridge, Modifiers, Rect, Result as RistrettoResult, ScreenInfo,
    SelectedFile, TrayIconConfig, WindowConfig, WindowGeometry, WindowId, WindowState,
};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

// Linux `<linux/fb.h>` ioctl numbers (identical across all Linux architectures).
const FBIOGET_VSCREENINFO: u32 = 0x4600;
const FBIOGET_FSCREENINFO: u32 = 0x4602;
const FB_TYPE_PACKED_PIXELS: u32 = 0;
const FB_VISUAL_TRUECOLOR: u32 = 2;
const FB_VISUAL_DIRECTCOLOR: u32 = 4;

#[cfg(any(target_env = "musl", target_env = "ohos", target_os = "android"))]
const fn to_ioctl_req(raw: u32) -> libc::Ioctl {
    raw.cast_signed()
}

#[cfg(all(
    not(any(target_env = "musl", target_env = "ohos", target_os = "android")),
    target_pointer_width = "64"
))]
fn to_ioctl_req(raw: u32) -> libc::Ioctl {
    libc::Ioctl::from(raw)
}

#[cfg(all(
    not(any(target_env = "musl", target_env = "ohos", target_os = "android")),
    target_pointer_width = "32"
))]
const fn to_ioctl_req(raw: u32) -> libc::Ioctl {
    raw
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbVarScreenInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FbFixScreenInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    fb_type: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

const _: () = assert!(size_of::<FbVarScreenInfo>() == 160);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<FbFixScreenInfo>() == 80 && std::mem::offset_of!(FbFixScreenInfo, line_length) == 48
);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(
    size_of::<FbFixScreenInfo>() == 68 && std::mem::offset_of!(FbFixScreenInfo, line_length) == 44
);

/// Named pixel formats supported for direct framebuffer encoding and `RISTRETTO_FBDEV_FORMAT`
/// overrides (covering standard Linux, PS3 `ps3fb`, and PS2 GS `ps2fb` 32/16-bpp modes).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FbdevPixelFormat {
    /// 32-bpp `0xAARRGGBB` (`red.offset == 16`, standard Linux / PS3 `ps3fb`).
    #[default]
    Xrgb8888,
    /// 32-bpp `0xAABBGGRR` (`red.offset == 0, blue.offset == 16`, PS2 GS `ps2fb` 32-bit native).
    Abgr8888,
    /// 16-bpp `RGB565` (`red=11:5, green=5:6, blue=0:5`).
    Rgb565,
    /// 16-bpp `RGBA5551` (`red=0:5, green=5:5, blue=10:5, alpha=15:1`, PS2 GS `PSMCT16` native).
    Rgba5551,
    /// 16-bpp `XRGB1555` (`red=10:5, green=5:5, blue=0:5`).
    Xrgb1555,
}

impl FbdevPixelFormat {
    /// Parses a named pixel format string (`xrgb8888` | `abgr8888` | `rgb565` | `rgba5551` |
    /// `xrgb1555` and PS2 aliases `ps2-32` / `ps2-16`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "xrgb8888" | "argb8888" | "bgra" | "rgb32" => Some(Self::Xrgb8888),
            "abgr8888" | "xbgr8888" | "rgba" | "ps2-32" => Some(Self::Abgr8888),
            "rgb565" | "565" => Some(Self::Rgb565),
            "rgba5551" | "abgr1555" | "ps2-16" => Some(Self::Rgba5551),
            "xrgb1555" | "argb1555" | "555" => Some(Self::Xrgb1555),
            _ => None,
        }
    }

    /// Parses `RISTRETTO_FBDEV_FORMAT` (`xrgb8888` | `abgr8888` | `rgb565` | `rgba5551` | `xrgb1555`).
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var("RISTRETTO_FBDEV_FORMAT").ok()?;
        Self::parse(&raw)
    }

    /// Bits per pixel for this format (`32` or `16`).
    #[must_use]
    pub const fn bits_per_pixel(self) -> u32 {
        match self {
            Self::Xrgb8888 | Self::Abgr8888 => 32,
            Self::Rgb565 | Self::Rgba5551 | Self::Xrgb1555 => 16,
        }
    }

    /// Bytes per pixel for this format (`4` for 32-bpp, `2` for 16-bpp).
    #[must_use]
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Xrgb8888 | Self::Abgr8888 => 4,
            Self::Rgb565 | Self::Rgba5551 | Self::Xrgb1555 => 2,
        }
    }

    /// Classifies a standard 16-bpp or 32-bpp Linux `fb_var_screeninfo` channel layout.
    #[must_use]
    pub const fn from_bitfields(
        bits_per_pixel: u32,
        red_offset: u32,
        green_length: u32,
        blue_offset: u32,
    ) -> Self {
        if bits_per_pixel <= 16 {
            if green_length == 6 {
                Self::Rgb565
            } else if red_offset < blue_offset {
                Self::Rgba5551
            } else {
                Self::Xrgb1555
            }
        } else if red_offset == 0 && blue_offset == 16 {
            Self::Abgr8888
        } else {
            Self::Xrgb8888
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ChannelSpec {
    offset: u8,
    length: u8,
}

impl ChannelSpec {
    fn from_fb(bf: FbBitfield, max_bits: u32) -> Option<Self> {
        if bf.msb_right != 0 || bf.length == 0 || bf.length > 8 {
            return None;
        }
        let end = bf.offset.checked_add(bf.length)?;
        if end > max_bits {
            return None;
        }
        Some(Self {
            offset: u8::try_from(bf.offset).ok()?,
            length: u8::try_from(bf.length).ok()?,
        })
    }

    fn optional_from_fb(bf: FbBitfield, max_bits: u32) -> Option<Self> {
        if bf.length == 0 {
            return None;
        }
        Self::from_fb(bf, max_bits)
    }

    #[inline]
    const fn mask(self) -> u32 {
        ((1u32 << self.length) - 1) << self.offset
    }

    #[inline]
    const fn pack(self, value8: u8) -> u32 {
        let shifted = (value8 as u32) >> (8 - self.length);
        shifted << self.offset
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FbPixelFormat {
    Xrgb8888Native,
    Abgr8888Native,
    Bpp32 {
        r: ChannelSpec,
        g: ChannelSpec,
        b: ChannelSpec,
        a: Option<ChannelSpec>,
    },
    Bpp24 {
        r: ChannelSpec,
        g: ChannelSpec,
        b: ChannelSpec,
    },
    Rgb565Native,
    Rgba5551Native,
    Xrgb1555Native,
    Bpp16 {
        r: ChannelSpec,
        g: ChannelSpec,
        b: ChannelSpec,
        a: Option<ChannelSpec>,
    },
}

impl From<FbdevPixelFormat> for FbPixelFormat {
    fn from(fmt: FbdevPixelFormat) -> Self {
        match fmt {
            FbdevPixelFormat::Xrgb8888 => Self::Xrgb8888Native,
            FbdevPixelFormat::Abgr8888 => Self::Abgr8888Native,
            FbdevPixelFormat::Rgb565 => Self::Rgb565Native,
            FbdevPixelFormat::Rgba5551 => Self::Rgba5551Native,
            FbdevPixelFormat::Xrgb1555 => Self::Xrgb1555Native,
        }
    }
}

impl FbPixelFormat {
    fn default_for_bpp(bpp: u32) -> Option<Self> {
        match bpp {
            32 => Some(Self::Xrgb8888Native),
            24 => Some(Self::Bpp24 {
                r: ChannelSpec {
                    offset: 16,
                    length: 8,
                },
                g: ChannelSpec {
                    offset: 8,
                    length: 8,
                },
                b: ChannelSpec {
                    offset: 0,
                    length: 8,
                },
            }),
            16 => Some(Self::Rgb565Native),
            _ => None,
        }
    }

    fn from_var_screeninfo(var: &FbVarScreenInfo) -> Option<Self> {
        if var.grayscale != 0 || var.nonstd != 0 || !matches!(var.bits_per_pixel, 16 | 24 | 32) {
            return None;
        }
        let max_bits = var.bits_per_pixel;
        let r = ChannelSpec::from_fb(var.red, max_bits)?;
        let g = ChannelSpec::from_fb(var.green, max_bits)?;
        let b = ChannelSpec::from_fb(var.blue, max_bits)?;
        if (r.mask() & g.mask()) != 0 || (r.mask() & b.mask()) != 0 || (g.mask() & b.mask()) != 0 {
            return None;
        }
        let rgb_mask = r.mask() | g.mask() | b.mask();
        let a = ChannelSpec::optional_from_fb(var.transp, max_bits)
            .filter(|ch| (ch.mask() & rgb_mask) == 0);
        match var.bits_per_pixel {
            32 => {
                if r.offset == 16
                    && r.length == 8
                    && g.offset == 8
                    && g.length == 8
                    && b.offset == 0
                    && b.length == 8
                {
                    Some(Self::Xrgb8888Native)
                } else if r.offset == 0
                    && r.length == 8
                    && g.offset == 8
                    && g.length == 8
                    && b.offset == 16
                    && b.length == 8
                {
                    Some(Self::Abgr8888Native)
                } else {
                    Some(Self::Bpp32 { r, g, b, a })
                }
            }
            24 => Some(Self::Bpp24 { r, g, b }),
            16 => {
                if r.offset == 11
                    && r.length == 5
                    && g.offset == 5
                    && g.length == 6
                    && b.offset == 0
                    && b.length == 5
                {
                    Some(Self::Rgb565Native)
                } else if r.offset == 0
                    && r.length == 5
                    && g.offset == 5
                    && g.length == 5
                    && b.offset == 10
                    && b.length == 5
                {
                    Some(Self::Rgba5551Native)
                } else if r.offset == 10
                    && r.length == 5
                    && g.offset == 5
                    && g.length == 5
                    && b.offset == 0
                    && b.length == 5
                    && a.is_none()
                {
                    Some(Self::Xrgb1555Native)
                } else {
                    Some(Self::Bpp16 { r, g, b, a })
                }
            }
            _ => None,
        }
    }

    const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Xrgb8888Native | Self::Abgr8888Native | Self::Bpp32 { .. } => 4,
            Self::Bpp24 { .. } => 3,
            Self::Rgb565Native
            | Self::Rgba5551Native
            | Self::Xrgb1555Native
            | Self::Bpp16 { .. } => 2,
        }
    }
}

struct ProbedFbdevInfo {
    geom: FbdevGeometry,
    format: FbPixelFormat,
    viewport_offset: usize,
    viewport_len: usize,
    smem_len: usize,
    smem_page_offset: usize,
}

enum IoctlProbe {
    Supported(ProbedFbdevInfo),
    Unsupported(String),
    Unavailable,
}

fn linux_page_size() -> usize {
    #[expect(
        unsafe_code,
        reason = "query OS page size via POSIX sysconf(_SC_PAGESIZE) for fb_mmap alignment"
    )]
    // SAFETY: `sysconf(_SC_PAGESIZE)` is thread-safe and takes no pointers.
    let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(raw)
        .ok()
        .filter(|&sz| sz.is_power_of_two())
        .unwrap_or(4096)
}

fn query_fbdev_ioctls(file: &File) -> Option<(FbVarScreenInfo, FbFixScreenInfo)> {
    let mut var = FbVarScreenInfo::default();
    let mut fix = FbFixScreenInfo::default();
    let var_req = to_ioctl_req(FBIOGET_VSCREENINFO);
    let fix_req = to_ioctl_req(FBIOGET_FSCREENINFO);
    #[expect(
        unsafe_code,
        reason = "query Linux fbdev FBIOGET_VSCREENINFO and FBIOGET_FSCREENINFO geometry"
    )]
    // SAFETY: `file` is a valid open descriptor and `var`/`fix` match the kernel `linux/fb.h`
    // struct layouts for `FBIOGET_VSCREENINFO` and `FBIOGET_FSCREENINFO`.
    let (rc_var, rc_fix) = unsafe {
        (
            libc::ioctl(file.as_raw_fd(), var_req, &raw mut var),
            libc::ioctl(file.as_raw_fd(), fix_req, &raw mut fix),
        )
    };
    (rc_var == 0 && rc_fix == 0).then_some((var, fix))
}

fn validate_probed_screeninfo(var: &FbVarScreenInfo, fix: &FbFixScreenInfo) -> IoctlProbe {
    validate_probed_screeninfo_with_page_size(var, fix, linux_page_size())
}

fn validate_probed_screeninfo_with_page_size(
    var: &FbVarScreenInfo,
    fix: &FbFixScreenInfo,
    page_size: usize,
) -> IoctlProbe {
    if fix.fb_type != FB_TYPE_PACKED_PIXELS {
        return IoctlProbe::Unsupported(format!(
            "unsupported fbdev type {} (requires FB_TYPE_PACKED_PIXELS)",
            fix.fb_type
        ));
    }
    if fix.visual != FB_VISUAL_TRUECOLOR && fix.visual != FB_VISUAL_DIRECTCOLOR {
        return IoctlProbe::Unsupported(format!(
            "unsupported fbdev visual {} (requires TrueColor or DirectColor)",
            fix.visual
        ));
    }
    let Some(format) = FbPixelFormat::from_var_screeninfo(var) else {
        return IoctlProbe::Unsupported(format!(
            "unsupported fbdev pixel format (bpp={}, grayscale={}, nonstd={})",
            var.bits_per_pixel, var.grayscale, var.nonstd
        ));
    };
    let width = var.xres;
    let height = var.yres;
    let bpp_bytes = format.bytes_per_pixel();
    let Some(visible_row_bytes) = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(bpp_bytes))
    else {
        return IoctlProbe::Unsupported("fbdev visible row byte size overflow".to_owned());
    };
    let stride_bytes = if fix.line_length == 0 {
        visible_row_bytes
    } else {
        let Ok(line_len) = usize::try_from(fix.line_length) else {
            return IoctlProbe::Unsupported("fbdev line_length exceeds usize".to_owned());
        };
        if line_len < visible_row_bytes {
            return IoctlProbe::Unsupported(format!(
                "fbdev line_length ({line_len}) is smaller than visible row ({visible_row_bytes})"
            ));
        }
        line_len
    };
    let geom = FbdevGeometry {
        width,
        height,
        stride_bytes,
        bits_per_pixel: var.bits_per_pixel,
    };
    let Some(viewport_len) = geom.checked_visible_span() else {
        return IoctlProbe::Unsupported(format!("invalid fbdev geometry: {geom:?}"));
    };
    let Some(x_off_bytes) = usize::try_from(var.xoffset)
        .ok()
        .and_then(|x| x.checked_mul(bpp_bytes))
    else {
        return IoctlProbe::Unsupported("fbdev xoffset overflow".to_owned());
    };
    if x_off_bytes
        .checked_add(visible_row_bytes)
        .is_none_or(|row_end| row_end > stride_bytes)
    {
        return IoctlProbe::Unsupported(format!(
            "fbdev xoffset ({} px) + xres ({width} px) exceeds line_length ({stride_bytes} bytes)",
            var.xoffset
        ));
    }
    let Some(viewport_offset) = usize::try_from(var.yoffset)
        .ok()
        .and_then(|y| y.checked_mul(stride_bytes))
        .and_then(|y_off| y_off.checked_add(x_off_bytes))
    else {
        return IoctlProbe::Unsupported("fbdev viewport offset overflow".to_owned());
    };
    let Some(total_needed) = viewport_offset.checked_add(viewport_len) else {
        return IoctlProbe::Unsupported("fbdev viewport span overflow".to_owned());
    };
    let Ok(smem_len) = usize::try_from(fix.smem_len) else {
        return IoctlProbe::Unsupported("fbdev smem_len exceeds usize".to_owned());
    };
    if smem_len == 0 || total_needed > smem_len {
        return IoctlProbe::Unsupported(format!(
            "fbdev visible viewport ({total_needed} bytes) exceeds smem_len ({smem_len} bytes)"
        ));
    }
    let mask = if page_size.is_power_of_two() {
        page_size - 1
    } else {
        4095
    };
    let smem_page_offset = usize::try_from(fix.smem_start).unwrap_or(0) & mask;
    IoctlProbe::Supported(ProbedFbdevInfo {
        geom,
        format,
        viewport_offset,
        viewport_len,
        smem_len,
        smem_page_offset,
    })
}

fn probe_ioctl_from_file(file: &File) -> IoctlProbe {
    let Some((var, fix)) = query_fbdev_ioctls(file) else {
        return IoctlProbe::Unavailable;
    };
    validate_probed_screeninfo(&var, &fix)
}

/// Scaling strategy for presenting AWT/VGA windows onto `/dev/fb0`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FbdevScaleMode {
    /// Aspect-preserving nearest-neighbor scaling filling the framebuffer (`RISTRETTO_FBDEV_SCALE=auto`).
    Auto,
    /// Crisp 1:1 centered blit with zero scaling CPU overhead (`RISTRETTO_FBDEV_SCALE=1x`).
    OneToOne,
    /// Stretch to fill the entire framebuffer (`RISTRETTO_FBDEV_SCALE=fill`).
    Fill,
}

impl FbdevScaleMode {
    /// Parses `RISTRETTO_FBDEV_SCALE` (`auto` | `1x` | `fit` | `fill`).
    #[must_use]
    pub fn from_env() -> Self {
        match std::env::var("RISTRETTO_FBDEV_SCALE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "1x" | "1:1" | "native" | "center" => Self::OneToOne,
            "fill" | "stretch" => Self::Fill,
            _ => Self::Auto,
        }
    }
}

/// Geometry of a Linux `/dev/fb*` framebuffer device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FbdevGeometry {
    pub width: u32,
    pub height: u32,
    pub stride_bytes: usize,
    pub bits_per_pixel: u32,
}

impl FbdevGeometry {
    /// Probes a Linux `/dev/fb*` device for visible resolution, stride, and supported pixel depth
    /// (`16`, `24`, or `32` bpp) via `FBIOGET_VSCREENINFO`/`FBIOGET_FSCREENINFO`, falling back to
    /// `/sys/class/graphics/<fb>/` (`mode`, `modes`, `virtual_size`) and optional
    /// `RISTRETTO_FBDEV_SIZE` / `RISTRETTO_FBDEV_FORMAT` overrides.
    #[must_use]
    pub fn probe(dev_path: &Path) -> Option<Self> {
        let explicit_size = std::env::var("RISTRETTO_FBDEV_SIZE")
            .ok()
            .and_then(|raw| parse_size_pair(&raw));
        let env_fmt = FbdevPixelFormat::from_env();

        if let Ok(file) = File::open(dev_path) {
            match probe_ioctl_from_file(&file) {
                IoctlProbe::Supported(probed) => {
                    if let Some(fmt) = env_fmt
                        && fmt.bits_per_pixel() != probed.geom.bits_per_pixel
                    {
                        return None;
                    }
                    if let Some((width, height)) = explicit_size {
                        let override_geom = Self {
                            width,
                            height,
                            stride_bytes: probed.geom.stride_bytes,
                            bits_per_pixel: probed.geom.bits_per_pixel,
                        };
                        let needed = override_geom.checked_visible_span()?;
                        if needed > probed.smem_len {
                            return None;
                        }
                        return Some(override_geom);
                    }
                    return Some(probed.geom);
                }
                IoctlProbe::Unsupported(_) => return None,
                IoctlProbe::Unavailable => {
                    if file
                        .metadata()
                        .is_ok_and(|m| m.file_type().is_char_device())
                    {
                        return None;
                    }
                }
            }
        }

        let fb_name = dev_path.file_name()?.to_str()?;
        let sys_dir = Path::new("/sys/class/graphics").join(fb_name);

        let (width, height) = if let Some(pair) = explicit_size {
            pair
        } else {
            probe_sysfs_visible_size(&sys_dir)?
        };
        let bits_per_pixel = if let Some(fmt) = env_fmt {
            fmt.bits_per_pixel()
        } else {
            std::fs::read_to_string(sys_dir.join("bits_per_pixel"))
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(32)
        };
        let bytes_per_pixel = FbPixelFormat::default_for_bpp(bits_per_pixel)?.bytes_per_pixel();
        let default_stride = usize::try_from(width).ok()?.checked_mul(bytes_per_pixel)?;
        let stride_bytes = std::fs::read_to_string(sys_dir.join("stride"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&s| s >= default_stride)
            .unwrap_or(default_stride);

        let geom = Self {
            width,
            height,
            stride_bytes,
            bits_per_pixel,
        };
        geom.checked_visible_span()?;
        Some(geom)
    }

    /// Validates dimensions, supported depth (`16`, `24`, `32` bpp), minimum stride, and overflow,
    /// returning the exact byte span from pixel `(0, 0)` through the last visible pixel
    /// `((height - 1) * stride_bytes + width * bytes_per_pixel)`.
    #[must_use]
    pub fn checked_visible_span(self) -> Option<usize> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let bpp_bytes = FbPixelFormat::default_for_bpp(self.bits_per_pixel)?.bytes_per_pixel();
        let visible_row_bytes = usize::try_from(self.width).ok()?.checked_mul(bpp_bytes)?;
        if self.stride_bytes < visible_row_bytes {
            return None;
        }
        let height = usize::try_from(self.height).ok()?;
        let last_row_offset = (height - 1).checked_mul(self.stride_bytes)?;
        let span = last_row_offset.checked_add(visible_row_bytes)?;
        (span > 0).then_some(span)
    }

    /// Validates dimensions, supported depth (`16`, `24`, `32` bpp), minimum stride, and overflow,
    /// returning the total full-stride framebuffer byte size (`stride_bytes * height`) when valid.
    #[must_use]
    pub fn checked_byte_len(self) -> Option<usize> {
        self.checked_visible_span()?;
        let height = usize::try_from(self.height).ok()?;
        let total = self.stride_bytes.checked_mul(height)?;
        (total > 0).then_some(total)
    }

    /// Total mapped framebuffer size in bytes.
    #[must_use]
    pub const fn byte_len(self) -> usize {
        self.stride_bytes.saturating_mul(self.height as usize)
    }
}

fn probe_sysfs_visible_size(sys_dir: &Path) -> Option<(u32, u32)> {
    if let Ok(mode) = std::fs::read_to_string(sys_dir.join("mode"))
        && let Some(pair) = parse_fb_mode_line(&mode)
    {
        return Some(pair);
    }
    if let Ok(modes) = std::fs::read_to_string(sys_dir.join("modes")) {
        for line in modes.lines() {
            if let Some(pair) = parse_fb_mode_line(line) {
                return Some(pair);
            }
        }
    }
    let raw = std::fs::read_to_string(sys_dir.join("virtual_size")).ok()?;
    parse_size_pair(&raw)
}

fn parse_fb_mode_line(raw: &str) -> Option<(u32, u32)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Linux sysfs fbdev mode format: `<prefix>:<width>x<height><flags>-<refresh>` (e.g. `U:1280x720p-0`).
    let body = trimmed.split_once(':').map_or(trimmed, |(_, after)| after);
    let (w_str, rest) = body.split_once('x').or_else(|| body.split_once('X'))?;
    let h_digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if h_digits.is_empty() {
        return None;
    }
    let w = w_str.trim().parse::<u32>().ok()?;
    let h = h_digits.parse::<u32>().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn parse_size_pair(raw: &str) -> Option<(u32, u32)> {
    let trimmed = raw.trim();
    let (w, h) = trimmed
        .split_once(',')
        .or_else(|| trimmed.split_once('x'))
        .or_else(|| trimmed.split_once('X'))?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Destination rectangle on `/dev/fb0` computed for a given source `(src_w, src_h)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlitTargetRect {
    pub dst_x: u32,
    pub dst_y: u32,
    pub dst_w: u32,
    pub dst_h: u32,
}

/// Computes the centered presentation rectangle on `(fb_w, fb_h)` for a source frame `(src_w, src_h)`.
#[must_use]
pub fn compute_blit_rect(
    src_w: u32,
    src_h: u32,
    fb_w: u32,
    fb_h: u32,
    mode: FbdevScaleMode,
) -> BlitTargetRect {
    if src_w == 0 || src_h == 0 || fb_w == 0 || fb_h == 0 {
        return BlitTargetRect {
            dst_x: 0,
            dst_y: 0,
            dst_w: 0,
            dst_h: 0,
        };
    }
    match mode {
        FbdevScaleMode::OneToOne => {
            let dst_w = src_w.min(fb_w);
            let dst_h = src_h.min(fb_h);
            BlitTargetRect {
                dst_x: (fb_w - dst_w) / 2,
                dst_y: (fb_h - dst_h) / 2,
                dst_w,
                dst_h,
            }
        }
        FbdevScaleMode::Fill => BlitTargetRect {
            dst_x: 0,
            dst_y: 0,
            dst_w: fb_w,
            dst_h: fb_h,
        },
        FbdevScaleMode::Auto => {
            // Preserve aspect ratio (`src_w / src_h`) within `(fb_w, fb_h)`.
            let lhs = u64::from(fb_w) * u64::from(src_h);
            let rhs = u64::from(fb_h) * u64::from(src_w);
            let (dst_w, dst_h) = if lhs <= rhs {
                let h = ((u64::from(fb_w) * u64::from(src_h)) / u64::from(src_w)).max(1);
                (fb_w, u32::try_from(h).unwrap_or(fb_h).min(fb_h))
            } else {
                let w = ((u64::from(fb_h) * u64::from(src_w)) / u64::from(src_h)).max(1);
                (u32::try_from(w).unwrap_or(fb_w).min(fb_w), fb_h)
            };
            BlitTargetRect {
                dst_x: (fb_w - dst_w) / 2,
                dst_y: (fb_h - dst_h) / 2,
                dst_w,
                dst_h,
            }
        }
    }
}

/// Scales one row of `0xAARRGGBB` `u32` pixels horizontally by exactly `2×`, using `PowerPC64`
/// Power ISA 2.02 VMX/AltiVec (`vmrghw` + `vmrglw`) when available on Cell PPE / `PowerPC` 970.
pub fn scale_row_2x_u32(src: &[u32], dst: &mut [u32]) {
    let pairs = src.len().min(dst.len() / 2);
    #[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
    {
        if ppc64_has_vmx_gui() && pairs >= 4 {
            #[expect(
                unsafe_code,
                reason = "dispatches runtime-checked Power ISA 2.02 VMX 2x pixel doubling kernel"
            )]
            // SAFETY: `ppc64_has_vmx_gui()` verified `AT_HWCAP & PPC_FEATURE_HAS_ALTIVEC`,
            // and `pairs` bounds both `src` (`>= pairs`) and `dst` (`>= pairs * 2`).
            let done = unsafe { scale_row_2x_u32_vmx(src, dst, pairs) };
            if let (Some(src_tail), Some(dst_tail)) =
                (src.get(done..pairs), dst.get_mut(done * 2..pairs * 2))
            {
                let (dst_pairs, _) = dst_tail.as_chunks_mut::<2>();
                for (&p, pair) in src_tail.iter().zip(dst_pairs.iter_mut()) {
                    *pair = [p, p];
                }
            }
            return;
        }
    }
    let (dst_pairs, _) = dst.as_chunks_mut::<2>();
    for (&p, pair) in src.iter().take(pairs).zip(dst_pairs.iter_mut()) {
        *pair = [p, p];
    }
}

#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
fn ppc64_has_vmx_gui() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    const AT_HWCAP: libc::c_ulong = 16;
    const PPC_FEATURE_HAS_ALTIVEC: libc::c_ulong = 0x1000_0000;
    static STATE: AtomicU8 = AtomicU8::new(0);

    let cached = STATE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    #[expect(unsafe_code, reason = "query Linux AT_HWCAP auxv for AltiVec/VMX")]
    // SAFETY: `getauxval` is thread-safe and read-only on Linux.
    let hwcap = unsafe { libc::getauxval(AT_HWCAP) };
    let has = (hwcap & PPC_FEATURE_HAS_ALTIVEC) != 0;
    STATE.store(if has { 2 } else { 1 }, Ordering::Relaxed);
    has
}

#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
#[expect(
    unsafe_code,
    reason = "PowerPC64 Power ISA 2.02 VMX 2x pixel-doubling kernel"
)]
unsafe fn scale_row_2x_u32_vmx(src: &[u32], dst: &mut [u32], pairs: usize) -> usize {
    #[repr(C, align(16))]
    struct VmxIn([u32; 4]);
    #[repr(C, align(16))]
    struct VmxOut([u32; 8]);

    let chunks = pairs / 4;
    let (src_chunks, _) = src.as_chunks::<4>();
    let (dst_chunks, _) = dst.as_chunks_mut::<8>();
    for (&in_quad, dst_oct) in src_chunks.iter().take(chunks).zip(dst_chunks.iter_mut()) {
        let in_buf = VmxIn(in_quad);
        let mut out_buf = VmxOut([0; 8]);
        // SAFETY: `in_buf` and `out_buf` are 16-byte aligned and `off` uses `reg_nonzero` because
        // `stvx`'s RA operand treats `r0` as literal `0`. On big-endian, `vmrghw` holds `[p0, p0,
        // p1, p1]` and `vmrglw` holds `[p2, p2, p3, p3]`; on little-endian, `lvx`/`stvx` reverse
        // 32-bit lane order so `v2` holds `[p0, p0, p1, p1]` and `v1` holds `[p2, p2, p3, p3]`.
        #[cfg(target_endian = "big")]
        unsafe {
            std::arch::asm!(
                ".machine push",
                ".machine altivec",
                "li {off}, 16",
                "lvx 0, 0, {in_p}",
                "vmrghw 1, 0, 0",
                "vmrglw 2, 0, 0",
                "stvx 1, 0, {out_p}",
                "stvx 2, {off}, {out_p}",
                ".machine pop",
                in_p = in(reg) in_buf.0.as_ptr(),
                out_p = in(reg) out_buf.0.as_mut_ptr(),
                off = out(reg_nonzero) _,
                out("v0") _, out("v1") _, out("v2") _,
                options(nostack, preserves_flags),
            );
        }
        #[cfg(target_endian = "little")]
        // SAFETY: `in_buf` and `out_buf` are 16-byte aligned and `off` uses `reg_nonzero` because
        // `stvx`'s RA operand treats `r0` as literal `0`. On little-endian, `lvx`/`stvx` reverse
        // 32-bit lane order so `v2` holds `[p0, p0, p1, p1]` and `v1` holds `[p2, p2, p3, p3]`.
        unsafe {
            std::arch::asm!(
                ".machine push",
                ".machine altivec",
                "li {off}, 16",
                "lvx 0, 0, {in_p}",
                "vmrghw 1, 0, 0",
                "vmrglw 2, 0, 0",
                "stvx 2, 0, {out_p}",
                "stvx 1, {off}, {out_p}",
                ".machine pop",
                in_p = in(reg) in_buf.0.as_ptr(),
                out_p = in(reg) out_buf.0.as_mut_ptr(),
                off = out(reg_nonzero) _,
                out("v0") _, out("v1") _, out("v2") _,
                options(nostack, preserves_flags),
            );
        }
        *dst_oct = out_buf.0;
    }
    chunks * 4
}

/// Blits an `0xAARRGGBB` source framebuffer into a `16`, `24`, or `32`-bpp destination buffer.
///
/// For 32-bpp `XRGB8888`, writes native `u32` bytes with zero endian swizzle on both big-endian
/// and little-endian hosts.
pub fn blit_argb32_to_fb(
    src_pixels: &[u32],
    src_w: u32,
    src_h: u32,
    fb_bytes: &mut [u8],
    geom: FbdevGeometry,
    mode: FbdevScaleMode,
    row_scratch: &mut Vec<u32>,
) {
    let Some(format) = FbPixelFormat::default_for_bpp(geom.bits_per_pixel) else {
        return;
    };
    blit_argb32_to_fb_with_format(
        src_pixels,
        src_w,
        src_h,
        fb_bytes,
        geom,
        format,
        mode,
        row_scratch,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal blit helper keeps all geometry and scratch buffers explicit without allocation"
)]
fn blit_argb32_to_fb_with_format(
    src_pixels: &[u32],
    src_w: u32,
    src_h: u32,
    fb_bytes: &mut [u8],
    geom: FbdevGeometry,
    format: FbPixelFormat,
    mode: FbdevScaleMode,
    row_scratch: &mut Vec<u32>,
) {
    let rect = compute_blit_rect(src_w, src_h, geom.width, geom.height, mode);
    if rect.dst_w == 0 || rect.dst_h == 0 || geom.checked_visible_span().is_none() {
        return;
    }

    let Ok(sw) = usize::try_from(src_w) else {
        return;
    };
    let Ok(sh) = usize::try_from(src_h) else {
        return;
    };
    let Ok(dw) = usize::try_from(rect.dst_w) else {
        return;
    };
    let Ok(dh) = usize::try_from(rect.dst_h) else {
        return;
    };
    let bpp_bytes = format.bytes_per_pixel();
    let Some(dx_bytes) = usize::try_from(rect.dst_x)
        .ok()
        .and_then(|x| x.checked_mul(bpp_bytes))
    else {
        return;
    };
    let Some(row_bytes) = dw.checked_mul(bpp_bytes) else {
        return;
    };
    let Ok(dst_y0) = usize::try_from(rect.dst_y) else {
        return;
    };

    if mode == FbdevScaleMode::OneToOne || (sw == dw && sh == dh) {
        // Fast 1:1 zero-scale row copy (crops centered when source exceeds framebuffer size).
        let crop_x = sw.saturating_sub(dw) / 2;
        let crop_y = sh.saturating_sub(dh) / 2;
        for y in 0..dh {
            let Some(src_start) = (crop_y + y)
                .checked_mul(sw)
                .and_then(|r| r.checked_add(crop_x))
            else {
                break;
            };
            let Some(dst_off) = (dst_y0 + y)
                .checked_mul(geom.stride_bytes)
                .and_then(|r| r.checked_add(dx_bytes))
            else {
                break;
            };
            if let (Some(src_row), Some(dst_slice)) = (
                src_pixels.get(src_start..src_start.saturating_add(dw)),
                fb_bytes.get_mut(dst_off..dst_off.saturating_add(row_bytes)),
            ) {
                write_u32_row_to_fb(src_row, dst_slice, format);
            }
        }
        return;
    }

    row_scratch.resize(dw, 0);
    let exact_2x_x = sw.checked_mul(2) == Some(dw);
    let x_map: Vec<usize> = if exact_2x_x {
        Vec::new()
    } else {
        (0..dw)
            .map(|x| {
                let scaled =
                    (u64::try_from(x).unwrap_or(0) * u64::from(src_w)) / u64::from(rect.dst_w);
                usize::try_from(scaled).unwrap_or(0)
            })
            .collect()
    };

    let mut last_src_y = usize::MAX;
    for y in 0..dh {
        let src_y_u64 = (u64::try_from(y).unwrap_or(0) * u64::from(src_h)) / u64::from(rect.dst_h);
        let src_y = usize::try_from(src_y_u64).unwrap_or(0);
        if src_y != last_src_y {
            if let Some(src_start) = src_y.checked_mul(sw)
                && let Some(src_row) = src_pixels.get(src_start..src_start.saturating_add(sw))
            {
                if exact_2x_x {
                    scale_row_2x_u32(src_row, row_scratch);
                } else {
                    for (dst_px, &sx) in row_scratch.iter_mut().zip(x_map.iter()) {
                        if let Some(&px) = src_row.get(sx) {
                            *dst_px = px;
                        }
                    }
                }
            }
            last_src_y = src_y;
        }
        let Some(dst_off) = (dst_y0 + y)
            .checked_mul(geom.stride_bytes)
            .and_then(|r| r.checked_add(dx_bytes))
        else {
            break;
        };
        if let Some(dst_slice) = fb_bytes.get_mut(dst_off..dst_off.saturating_add(row_bytes)) {
            write_u32_row_to_fb(row_scratch, dst_slice, format);
        }
    }
}

#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
fn mips_has_r5900_mmi_gui() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(0);
    let cached = STATE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    // Standard 32-bit O32 `frno7/linux` (`CONFIG_32BIT=y`) kernels only save/restore the lower
    // 32 bits of `$8..$15` on IRQ preemption; do not auto-enable 128-bit MMI from `/proc/cpuinfo`.
    // Require BOTH explicit opt-in (`RISTRETTO_MIPS_MMI=1`) on 128-bit-context-saving kernels AND
    // `/proc/cpuinfo` confirming an R5900 CPU (preventing SIGILL on non-R5900 MIPS32 CPUs).
    let opted_in = matches!(
        std::env::var("RISTRETTO_MIPS_MMI").ok().as_deref(),
        Some("1" | "true" | "on")
    );
    let has = opted_in
        && std::fs::read_to_string("/proc/cpuinfo")
            .is_ok_and(|s| s.contains("R5900") || s.contains("r5900"));
    STATE.store(if has { 2 } else { 1 }, Ordering::Relaxed);
    has
}

/// R5900 128-bit MMI bulk quadword copy (`lq`/`sq`) for 16-byte aligned spans.
///
/// Unrolls 2 quadwords (32 bytes / 8 pixels) per loop iteration so the backward branch distance
/// stays strictly beyond the `PlayStation` 2 R5900 short-loop errata window (`-5 <= disp < 0`).
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[expect(
    unsafe_code,
    reason = "PlayStation 2 R5900 128-bit MMI quadword framebuffer copy"
)]
#[inline(never)]
unsafe fn copy_xrgb8888_r5900_mmi(src: &[u32], dst: &mut [u8]) -> usize {
    let count = src.len().min(dst.len() / 4);
    let src_ptr = src.as_ptr().cast::<u8>();
    let dst_ptr = dst.as_mut_ptr();
    if !(src_ptr as usize).is_multiple_of(16) || !(dst_ptr as usize).is_multiple_of(16) {
        return 0;
    }
    let quads = count / 4;
    let pairs = quads / 2;
    for p in 0..pairs {
        let byte_off = p * 32;
        // SAFETY: `src_ptr + byte_off` and `dst_ptr + byte_off` are 16-byte aligned and valid
        // for 32 bytes; R5900 MMI support was verified at runtime.
        unsafe {
            std::arch::asm!(
                ".word 0x78880000", // lq $8,  0($4)
                ".word 0x78890010", // lq $9, 16($4)
                ".word 0x7ca80000", // sq $8,  0($5)
                ".word 0x7ca90010", // sq $9, 16($5)
                in("$4") src_ptr.add(byte_off),
                in("$5") dst_ptr.add(byte_off),
                out("$8") _,
                out("$9") _,
                options(nostack),
            );
        }
    }
    if (quads & 1) != 0 {
        let byte_off = pairs * 32;
        // SAFETY: `src_ptr + byte_off` and `dst_ptr + byte_off` are 16-byte aligned and valid
        // for 16 bytes; R5900 MMI support was verified at runtime.
        unsafe {
            std::arch::asm!(
                ".word 0x78880000", // lq $8, 0($4)
                ".word 0x7ca80000", // sq $8, 0($5)
                in("$4") src_ptr.add(byte_off),
                in("$5") dst_ptr.add(byte_off),
                out("$8") _,
                options(nostack),
            );
        }
    }
    quads * 4
}

/// Encodes a row of `0xAARRGGBB` `u32` pixels into the named [`FbdevPixelFormat`].
#[inline]
pub fn encode_argb32_row_to_fb(src: &[u32], dst: &mut [u8], format: FbdevPixelFormat) {
    write_u32_row_to_fb(src, dst, format.into());
}

#[inline]
fn write_xrgb8888_row(src: &[u32], dst: &mut [u8]) {
    #[cfg_attr(
        not(all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux",
            not(miri)
        )),
        expect(unused_mut, reason = "mutated by R5900 MMI fast path on MIPS Linux")
    )]
    let mut offset = 0usize;
    #[cfg(all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        not(miri)
    ))]
    if mips_has_r5900_mmi_gui() && src.len() >= 4 {
        #[expect(
            unsafe_code,
            reason = "dispatches runtime-checked PS2 R5900 MMI 128-bit row copy"
        )]
        {
            // SAFETY: `mips_has_r5900_mmi_gui()` verified opt-in R5900 CPU support.
            offset = unsafe { copy_xrgb8888_r5900_mmi(src, dst) };
        }
    }
    if let (Some(src_tail), Some(dst_tail)) = (src.get(offset..), dst.get_mut(offset * 4..)) {
        let (dst_chunks, _) = dst_tail.as_chunks_mut::<4>();
        for (&px, chunk) in src_tail.iter().zip(dst_chunks.iter_mut()) {
            *chunk = px.to_ne_bytes();
        }
    }
}

#[inline]
fn write_u32_row_to_fb(src: &[u32], dst: &mut [u8], format: FbPixelFormat) {
    match format {
        FbPixelFormat::Xrgb8888Native => write_xrgb8888_row(src, dst),
        FbPixelFormat::Abgr8888Native => {
            // Convert 0xAARRGGBB -> 0xAABBGGRR (PS2 GS native 32-bit format).
            let (dst_chunks, _) = dst.as_chunks_mut::<4>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let swapped =
                    (px & 0xFF00_FF00) | ((px & 0x00FF_0000) >> 16) | ((px & 0x0000_00FF) << 16);
                *chunk = swapped.to_ne_bytes();
            }
        }
        FbPixelFormat::Bpp32 { r, g, b, a } => {
            let (dst_chunks, _) = dst.as_chunks_mut::<4>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let av = ((px >> 24) & 0xFF) as u8;
                let rv = ((px >> 16) & 0xFF) as u8;
                let gv = ((px >> 8) & 0xFF) as u8;
                let bv = (px & 0xFF) as u8;
                let packed = r.pack(rv) | g.pack(gv) | b.pack(bv) | a.map_or(0, |ch| ch.pack(av));
                *chunk = packed.to_ne_bytes();
            }
        }
        FbPixelFormat::Bpp24 { r, g, b } => {
            let (dst_chunks, _) = dst.as_chunks_mut::<3>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let rv = ((px >> 16) & 0xFF) as u8;
                let gv = ((px >> 8) & 0xFF) as u8;
                let bv = (px & 0xFF) as u8;
                let packed = r.pack(rv) | g.pack(gv) | b.pack(bv);
                let b0 = (packed & 0xFF) as u8;
                let b1 = ((packed >> 8) & 0xFF) as u8;
                let b2 = ((packed >> 16) & 0xFF) as u8;
                #[cfg(target_endian = "big")]
                {
                    *chunk = [b2, b1, b0];
                }
                #[cfg(target_endian = "little")]
                {
                    *chunk = [b0, b1, b2];
                }
            }
        }
        FbPixelFormat::Rgb565Native => {
            let (dst_chunks, _) = dst.as_chunks_mut::<2>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let r = ((px >> 19) & 0x1F) as u16;
                let g = ((px >> 10) & 0x3F) as u16;
                let b = ((px >> 3) & 0x1F) as u16;
                *chunk = ((r << 11) | (g << 5) | b).to_ne_bytes();
            }
        }
        FbPixelFormat::Rgba5551Native => {
            // PS2 GS native 16-bit format: R[4:0] | G[9:5] | B[14:10] | A[15]=1.
            let (dst_chunks, _) = dst.as_chunks_mut::<2>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let r = ((px >> 19) & 0x1F) as u16;
                let g = ((px >> 11) & 0x1F) as u16;
                let b = ((px >> 3) & 0x1F) as u16;
                *chunk = (0x8000 | (b << 10) | (g << 5) | r).to_ne_bytes();
            }
        }
        FbPixelFormat::Xrgb1555Native => {
            let (dst_chunks, _) = dst.as_chunks_mut::<2>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let r = ((px >> 19) & 0x1F) as u16;
                let g = ((px >> 11) & 0x1F) as u16;
                let b = ((px >> 3) & 0x1F) as u16;
                *chunk = ((r << 10) | (g << 5) | b).to_ne_bytes();
            }
        }
        FbPixelFormat::Bpp16 { r, g, b, a } => {
            let (dst_chunks, _) = dst.as_chunks_mut::<2>();
            for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
                let av = ((px >> 24) & 0xFF) as u8;
                let rv = ((px >> 16) & 0xFF) as u8;
                let gv = ((px >> 8) & 0xFF) as u8;
                let bv = (px & 0xFF) as u8;
                let packed = u16::try_from(
                    r.pack(rv) | g.pack(gv) | b.pack(bv) | a.map_or(0, |ch| ch.pack(av)),
                )
                .unwrap_or(0);
                *chunk = packed.to_ne_bytes();
            }
        }
    }
}

enum FbTarget {
    Mmap {
        mmap: memmap2::MmapMut,
        viewport_offset: usize,
        viewport_len: usize,
    },
    FileFallback {
        file: File,
        shadow: Vec<u8>,
        viewport_offset: u64,
    },
}

struct FbPresentState {
    target: FbTarget,
    geom: FbdevGeometry,
    format: FbPixelFormat,
    scale_mode: FbdevScaleMode,
    row_scratch: Vec<u32>,
    last_window_dims: Option<(u32, u32)>,
}

fn zero_visible_rows(buf: &mut [u8], geom: FbdevGeometry, bpp_bytes: usize) {
    let Ok(width) = usize::try_from(geom.width) else {
        return;
    };
    let Ok(height) = usize::try_from(geom.height) else {
        return;
    };
    let Some(row_bytes) = width.checked_mul(bpp_bytes) else {
        return;
    };
    for y in 0..height {
        let Some(off) = y.checked_mul(geom.stride_bytes) else {
            break;
        };
        if let Some(row) = buf.get_mut(off..off.saturating_add(row_bytes)) {
            row.fill(0);
        }
    }
}

impl FbPresentState {
    fn clear_black(&mut self) {
        let geom = self.geom;
        let bpp_bytes = self.format.bytes_per_pixel();
        match &mut self.target {
            FbTarget::Mmap {
                mmap,
                viewport_offset,
                viewport_len,
            } => {
                if let Some(slice) =
                    mmap.get_mut(*viewport_offset..viewport_offset.saturating_add(*viewport_len))
                {
                    zero_visible_rows(slice, geom, bpp_bytes);
                }
            }
            FbTarget::FileFallback {
                file,
                shadow,
                viewport_offset,
            } => {
                zero_visible_rows(shadow.as_mut_slice(), geom, bpp_bytes);
                let _ = file.write_all_at(shadow, *viewport_offset);
            }
        }
    }

    fn present(&mut self, pixels: &[u32], width: u32, height: u32) {
        if self.last_window_dims != Some((width, height)) {
            self.clear_black();
            self.last_window_dims = Some((width, height));
        }
        let geom = self.geom;
        let format = self.format;
        let mode = self.scale_mode;
        match &mut self.target {
            FbTarget::Mmap {
                mmap,
                viewport_offset,
                viewport_len,
            } => {
                if let Some(slice) =
                    mmap.get_mut(*viewport_offset..viewport_offset.saturating_add(*viewport_len))
                {
                    blit_argb32_to_fb_with_format(
                        pixels,
                        width,
                        height,
                        slice,
                        geom,
                        format,
                        mode,
                        &mut self.row_scratch,
                    );
                }
            }
            FbTarget::FileFallback {
                file,
                shadow,
                viewport_offset,
            } => {
                blit_argb32_to_fb_with_format(
                    pixels,
                    width,
                    height,
                    shadow.as_mut_slice(),
                    geom,
                    format,
                    mode,
                    &mut self.row_scratch,
                );
                let _ = file.write_all_at(shadow, *viewport_offset);
            }
        }
    }
}

fn open_fb_char_device(
    path: &Path,
    file: File,
    geom: FbdevGeometry,
    visible_span: usize,
    format_override: Option<FbdevPixelFormat>,
) -> io::Result<(FbTarget, FbPixelFormat)> {
    // Require validated FBIOGET_VSCREENINFO/FBIOGET_FSCREENINFO before ever calling `mmap`
    // on a character device so `smem_len`, visual, and pixel format are kernel-verified.
    let probed = match probe_ioctl_from_file(&file) {
        IoctlProbe::Supported(info) => info,
        IoctlProbe::Unsupported(reason) => {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, reason));
        }
        IoctlProbe::Unavailable => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "fbdev character device {} does not support FBIOGET_VSCREENINFO/FBIOGET_FSCREENINFO",
                    path.display()
                ),
            ));
        }
    };
    if probed.geom.bits_per_pixel != geom.bits_per_pixel {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "fbdev bits_per_pixel mismatch: device has {}, requested {}",
                probed.geom.bits_per_pixel, geom.bits_per_pixel
            ),
        ));
    }
    let resolved_format = if let Some(fmt) = format_override {
        if fmt.bits_per_pixel() != probed.geom.bits_per_pixel {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "fbdev format override {fmt:?} ({} bpp) does not match device ({} bpp)",
                    fmt.bits_per_pixel(),
                    probed.geom.bits_per_pixel
                ),
            ));
        }
        FbPixelFormat::from(fmt)
    } else {
        probed.format
    };
    let (viewport_offset, viewport_len) = if probed.geom == geom {
        (probed.viewport_offset, probed.viewport_len)
    } else {
        (0, visible_span)
    };
    let mapped_len = viewport_offset.checked_add(viewport_len).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "fbdev mapping size overflow")
    })?;
    if mapped_len > probed.smem_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "fbdev geometry ({mapped_len} bytes) exceeds device smem_len ({} bytes)",
                probed.smem_len
            ),
        ));
    }
    // Linux `fb_mmap` rounds `smem_start` down to the OS page boundary, so pixel (0, 0) begins at
    // `smem_page_offset = smem_start & (page_size - 1)` inside the mapping (important on 64 KiB
    // page kernels such as `powerpc64` when `smem_start` is only 4 KiB-aligned).
    let mmap_viewport_offset = probed
        .smem_page_offset
        .checked_add(viewport_offset)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "fbdev mmap offset overflow"))?;
    let mmap_len = mmap_viewport_offset
        .checked_add(viewport_len)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "fbdev mapping size overflow")
        })?;
    #[expect(
        unsafe_code,
        reason = "mmap Linux /dev/fb* character device framebuffer for zero-copy presentation"
    )]
    // SAFETY: `file` is a kernel-verified Linux fbdev character device whose `FBIOGET_FSCREENINFO`
    // reported `smem_len >= viewport_offset + viewport_len` (and `fb_mmap` maps
    // `PAGE_ALIGN(smem_page_offset + smem_len)`), and all accesses are serialized behind
    // `FbPresentState`.
    let target = match unsafe { memmap2::MmapOptions::new().len(mmap_len).map_mut(&file) } {
        Ok(mmap) => FbTarget::Mmap {
            mmap,
            viewport_offset: mmap_viewport_offset,
            viewport_len,
        },
        Err(_) => FbTarget::FileFallback {
            file,
            shadow: vec![0u8; viewport_len],
            viewport_offset: u64::try_from(viewport_offset).unwrap_or(0),
        },
    };
    Ok((target, resolved_format))
}

fn open_fb_target(
    path: &Path,
    geom: FbdevGeometry,
    visible_span: usize,
    default_format: FbPixelFormat,
    format_override: Option<FbdevPixelFormat>,
) -> io::Result<(FbTarget, FbPixelFormat)> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let metadata = file.metadata()?;
    let file_type = metadata.file_type();

    #[expect(
        clippy::filetype_is_file,
        reason = "regular backing files are intentionally distinguished from /dev/fb* character devices"
    )]
    let is_regular_file = file_type.is_file();

    if is_regular_file {
        let required_len = u64::try_from(visible_span).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "framebuffer size exceeds u64 file length",
            )
        })?;
        if metadata.len() < required_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "fbdev backing file {} is too small ({} bytes < {required_len} bytes)",
                    path.display(),
                    metadata.len()
                ),
            ));
        }
        // Use positioned file I/O rather than `mmap` for regular files so external truncation
        // can never trigger `SIGBUS`.
        let shadow_len = geom.checked_byte_len().unwrap_or(visible_span);
        let target_len = usize::try_from(metadata.len())
            .ok()
            .filter(|&file_len| file_len >= shadow_len)
            .map_or(visible_span, |_| shadow_len);
        let format = format_override.map_or(default_format, FbPixelFormat::from);
        return Ok((
            FbTarget::FileFallback {
                file,
                shadow: vec![0u8; target_len],
                viewport_offset: 0,
            },
            format,
        ));
    }

    if !file_type.is_char_device() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "fbdev path {} is neither a character device nor a regular file",
                path.display()
            ),
        ));
    }

    open_fb_char_device(path, file, geom, visible_span, format_override)
}

/// Direct Linux `/dev/fb0` (PS3 `ps3fb` / PS2 `ps2fb`) [`DisplayBackend`] wrapping
/// [`VirtualDisplayBackend`] and an optional [`EvdevReader`] for keyboard + `DualShock` 2/3 / USB
/// gamepad input.
pub struct FbdevDisplayBackend {
    evdev: Option<EvdevReader>,
    virtual_backend: Arc<VirtualDisplayBackend>,
    presenter: Arc<Mutex<FbPresentState>>,
    device_path: PathBuf,
}

impl std::fmt::Debug for FbdevDisplayBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FbdevDisplayBackend")
            .field("device_path", &self.device_path)
            .finish_non_exhaustive()
    }
}

impl Drop for FbdevDisplayBackend {
    fn drop(&mut self) {
        // Stop and join the evdev thread before releasing `virtual_backend` and `presenter`.
        self.evdev = None;
    }
}

impl FbdevDisplayBackend {
    /// Checks whether a usable Linux framebuffer device (default `/dev/fb0`, overridable via
    /// `RISTRETTO_FBDEV_PATH`) exists, has a supported pixel format, and is readable/writable.
    #[must_use]
    pub fn is_available() -> bool {
        let path = default_fbdev_path();
        let env_fmt = FbdevPixelFormat::from_env();
        let Some(geom) = FbdevGeometry::probe(&path) else {
            return false;
        };
        let Some(visible_span) = geom.checked_visible_span() else {
            return false;
        };
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            return false;
        };
        let Ok(metadata) = file.metadata() else {
            return false;
        };
        let file_type = metadata.file_type();
        #[expect(
            clippy::filetype_is_file,
            reason = "regular backing files are intentionally distinguished from /dev/fb* character devices"
        )]
        if file_type.is_file() {
            u64::try_from(visible_span).is_ok_and(|need| metadata.len() >= need)
        } else {
            file_type.is_char_device()
                && matches!(
                    probe_ioctl_from_file(&file),
                    IoctlProbe::Supported(info)
                        if env_fmt.is_none_or(|f| f.bits_per_pixel() == info.geom.bits_per_pixel)
                )
        }
    }

    /// Opens the default `/dev/fb0` (or `RISTRETTO_FBDEV_PATH`) framebuffer and starts `evdev`
    /// keyboard + `DualShock` 2/3 gamepad polling.
    ///
    /// # Errors
    /// Returns an I/O error if the framebuffer cannot be probed or opened.
    pub fn open_default() -> io::Result<Arc<Self>> {
        let path = default_fbdev_path();
        let env_fmt = FbdevPixelFormat::from_env();
        let geom = FbdevGeometry::probe(&path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unable to probe fbdev geometry for {}", path.display()),
            )
        })?;
        Self::open_internal(&path, geom, env_fmt, FbdevScaleMode::from_env(), true)
    }

    /// Opens a framebuffer device or backing file with explicit geometry (also used for tests).
    ///
    /// # Errors
    /// Returns an I/O error if `path` cannot be opened, if `geom` has unsupported/invalid
    /// dimensions or bit depth, or if a regular backing file is smaller than `geom.byte_len()`.
    pub fn open_with_geometry(
        path: &Path,
        geom: FbdevGeometry,
        scale_mode: FbdevScaleMode,
        enable_evdev: bool,
    ) -> io::Result<Arc<Self>> {
        Self::open_internal(path, geom, None, scale_mode, enable_evdev)
    }

    /// Opens a framebuffer device or backing file with explicit geometry and named
    /// [`FbdevPixelFormat`] (e.g., PS2 GS `ABGR8888` or `RGBA5551`).
    ///
    /// # Errors
    /// Returns an I/O error if `format.bits_per_pixel()` mismatches `geom.bits_per_pixel`, if
    /// `path` cannot be opened, or if the backing device/file is incompatible.
    pub fn open_with_format(
        path: &Path,
        geom: FbdevGeometry,
        format: FbdevPixelFormat,
        scale_mode: FbdevScaleMode,
        enable_evdev: bool,
    ) -> io::Result<Arc<Self>> {
        if format.bits_per_pixel() != geom.bits_per_pixel {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "fbdev pixel format {format:?} ({} bpp) does not match geometry ({} bpp)",
                    format.bits_per_pixel(),
                    geom.bits_per_pixel
                ),
            ));
        }
        Self::open_internal(path, geom, Some(format), scale_mode, enable_evdev)
    }

    fn open_internal(
        path: &Path,
        geom: FbdevGeometry,
        format_override: Option<FbdevPixelFormat>,
        scale_mode: FbdevScaleMode,
        enable_evdev: bool,
    ) -> io::Result<Arc<Self>> {
        let visible_span = geom.checked_visible_span().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid or unsupported fbdev geometry: {geom:?}"),
            )
        })?;
        let default_format =
            FbPixelFormat::default_for_bpp(geom.bits_per_pixel).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsupported fbdev bits_per_pixel: {}", geom.bits_per_pixel),
                )
            })?;
        if let Some(fmt) = format_override
            && fmt.bits_per_pixel() != geom.bits_per_pixel
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "fbdev pixel format {fmt:?} ({} bpp) does not match geometry ({} bpp)",
                    fmt.bits_per_pixel(),
                    geom.bits_per_pixel
                ),
            ));
        }
        let (target, format) =
            open_fb_target(path, geom, visible_span, default_format, format_override)?;

        let virtual_backend = Arc::new(VirtualDisplayBackend::new(geom.width, geom.height));
        let presenter = Arc::new(Mutex::new(FbPresentState {
            target,
            geom,
            format,
            scale_mode,
            row_scratch: Vec::new(),
            last_window_dims: None,
        }));
        presenter.lock().clear_black();

        // Capture Weak references so `virtual_backend -> flush_callback` never creates a reference
        // cycle that would leak the mmap or file descriptor on Drop.
        let vb_cb = Arc::downgrade(&virtual_backend);
        let pres_cb = Arc::downgrade(&presenter);
        virtual_backend.set_flush_callback(Arc::new(move |win_opt| {
            let (Some(vb), Some(pres)) = (vb_cb.upgrade(), pres_cb.upgrade()) else {
                return;
            };
            let target_win = win_opt.or_else(|| {
                vb.all_window_snapshots()
                    .into_iter()
                    .rev()
                    .find(|w| w.visible)
                    .map(|w| w.id)
            });
            if let Some(wid) = target_win {
                vb.with_visible_surface(wid, &mut |pixels, w, h| {
                    pres.lock().present(pixels, w, h);
                });
            }
        }));

        let evdev = enable_evdev.then(|| EvdevReader::spawn(Arc::clone(&virtual_backend)));

        Ok(Arc::new(Self {
            evdev,
            virtual_backend,
            presenter,
            device_path: path.to_path_buf(),
        }))
    }

    /// Returns the underlying [`VirtualDisplayBackend`].
    #[must_use]
    pub fn virtual_backend(&self) -> &Arc<VirtualDisplayBackend> {
        &self.virtual_backend
    }
}

fn default_fbdev_path() -> PathBuf {
    std::env::var_os("RISTRETTO_FBDEV_PATH")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/dev/fb0"), PathBuf::from)
}

impl DisplayBackend for FbdevDisplayBackend {
    fn is_headful(&self) -> bool {
        true
    }
    fn screens(&self) -> Vec<ScreenInfo> {
        self.virtual_backend.screens()
    }
    fn create_window(&self, config: WindowConfig) -> RistrettoResult<WindowId> {
        self.virtual_backend.create_window(config)
    }
    fn destroy_window(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.destroy_window(window)
    }
    fn set_visible(&self, window: WindowId, visible: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_visible(window, visible)?;
        if visible {
            self.flush(Some(window));
        }
        Ok(())
    }
    fn set_bounds(
        &self,
        window: WindowId,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> RistrettoResult<()> {
        self.virtual_backend.set_bounds(window, x, y, width, height)
    }
    fn geometry(&self, window: WindowId) -> Option<WindowGeometry> {
        self.virtual_backend.geometry(window)
    }
    fn set_title(&self, window: WindowId, title: &str) -> RistrettoResult<()> {
        self.virtual_backend.set_title(window, title)
    }
    fn set_resizable(&self, window: WindowId, resizable: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_resizable(window, resizable)
    }
    fn set_decorated(&self, window: WindowId, decorated: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_decorated(window, decorated)
    }
    fn set_always_on_top(&self, window: WindowId, always_on_top: bool) -> RistrettoResult<()> {
        self.virtual_backend
            .set_always_on_top(window, always_on_top)
    }
    fn set_state(&self, window: WindowId, state: WindowState) -> RistrettoResult<()> {
        self.virtual_backend.set_state(window, state)
    }
    fn state(&self, window: WindowId) -> WindowState {
        self.virtual_backend.state(window)
    }
    fn set_min_max_size(
        &self,
        window: WindowId,
        min: Option<(u32, u32)>,
        max: Option<(u32, u32)>,
    ) -> RistrettoResult<()> {
        self.virtual_backend.set_min_max_size(window, min, max)
    }
    fn set_icon(
        &self,
        window: WindowId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> RistrettoResult<()> {
        self.virtual_backend.set_icon(window, width, height, rgba)
    }
    fn set_cursor(&self, window: WindowId, cursor: CursorKind) -> RistrettoResult<()> {
        self.virtual_backend.set_cursor(window, cursor)
    }
    fn set_opacity(&self, window: WindowId, opacity: f32) -> RistrettoResult<()> {
        self.virtual_backend.set_opacity(window, opacity)
    }
    fn focus_window(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.focus_window(window)
    }
    fn to_front(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.to_front(window)
    }
    fn to_back(&self, window: WindowId) -> RistrettoResult<()> {
        self.virtual_backend.to_back(window)
    }
    fn focused_window(&self) -> Option<WindowId> {
        self.virtual_backend.focused_window()
    }
    fn window_list(&self) -> Vec<WindowId> {
        self.virtual_backend.window_list()
    }
    fn with_surface_mut(&self, window: WindowId, f: &mut dyn FnMut(&mut [u32], u32, u32)) -> bool {
        self.virtual_backend.with_surface_mut(window, f)
    }
    fn with_surface_mut_dirty(
        &self,
        window: WindowId,
        dirty: Option<Rect>,
        f: &mut dyn FnMut(&mut [u32], u32, u32),
    ) -> bool {
        self.virtual_backend
            .with_surface_mut_dirty(window, dirty, f)
    }
    fn with_surface(&self, window: WindowId, f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
        self.virtual_backend.with_surface(window, f)
    }
    fn mark_dirty(&self, window: WindowId, rect: Option<Rect>) {
        self.virtual_backend.mark_dirty(window, rect);
    }
    fn flush(&self, window: Option<WindowId>) {
        self.virtual_backend.flush(window);
    }
    fn poll_event(&self) -> Option<DisplayEvent> {
        self.virtual_backend.poll_event()
    }
    fn wait_event(&self, timeout_ms: u64) -> Option<DisplayEvent> {
        self.virtual_backend.wait_event(timeout_ms)
    }
    fn push_event(&self, event: DisplayEvent) {
        self.virtual_backend.push_event(event);
    }
    fn wakeup(&self) {
        self.virtual_backend.wakeup();
    }
    fn event_notify(&self) -> Option<Arc<Notify>> {
        self.virtual_backend.event_notify()
    }
    fn pointer_position(&self) -> (i32, i32) {
        self.virtual_backend.pointer_position()
    }
    fn modifier_state(&self) -> Modifiers {
        self.virtual_backend.modifier_state()
    }
    fn set_pointer_position(&self, x: i32, y: i32) -> RistrettoResult<()> {
        self.virtual_backend.set_pointer_position(x, y)
    }
    fn capture_screen(&self, rect: Rect) -> RistrettoResult<Vec<u32>> {
        self.virtual_backend.capture_screen(rect)
    }
    fn beep(&self) {
        self.virtual_backend.beep();
    }
    fn clipboard_get(&self) -> Option<ClipboardData> {
        self.virtual_backend.clipboard_get()
    }
    fn clipboard_set(&self, data: ClipboardData) -> RistrettoResult<()> {
        self.virtual_backend.clipboard_set(data)
    }
    fn show_file_dialog(
        &self,
        request: FileDialogRequest,
    ) -> RistrettoResult<Option<Vec<SelectedFile>>> {
        self.virtual_backend.show_file_dialog(request)
    }
    fn desktop_action(&self, action: DesktopAction) -> RistrettoResult<bool> {
        self.virtual_backend.desktop_action(action)
    }
    fn tray_add(&self, config: TrayIconConfig) -> RistrettoResult<u64> {
        self.virtual_backend.tray_add(config)
    }
    fn tray_update(&self, config: TrayIconConfig) -> RistrettoResult<()> {
        self.virtual_backend.tray_update(config)
    }
    fn tray_remove(&self, id: u64) -> RistrettoResult<()> {
        self.virtual_backend.tray_remove(id)
    }
    fn tray_notify(&self, id: u64, caption: &str, text: &str) -> RistrettoResult<()> {
        self.virtual_backend.tray_notify(id, caption, text)
    }
    fn taskbar_set_badge(&self, badge: Option<&str>) -> RistrettoResult<()> {
        self.virtual_backend.taskbar_set_badge(badge)
    }
    fn taskbar_set_progress(&self, value: Option<i32>) -> RistrettoResult<()> {
        self.virtual_backend.taskbar_set_progress(value)
    }
    fn system_colors(&self) -> [u32; 26] {
        self.virtual_backend.system_colors()
    }
    fn js_bridge(&self) -> Option<Arc<dyn JsBridge>> {
        self.virtual_backend.js_bridge()
    }
    fn audio_bridge(&self) -> Option<Arc<dyn AudioBridge>> {
        self.virtual_backend.audio_bridge()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fbdev_kernel_struct_sizes_and_mode_parsing() {
        assert_eq!(size_of::<FbVarScreenInfo>(), 160);
        let expected_fix = if size_of::<libc::c_ulong>() == 8 {
            80
        } else {
            68
        };
        assert_eq!(size_of::<FbFixScreenInfo>(), expected_fix);

        assert_eq!(parse_fb_mode_line("U:1280x720p-0"), Some((1280, 720)));
        assert_eq!(parse_fb_mode_line("D:1920x1080p-60\n"), Some((1920, 1080)));
        assert_eq!(parse_fb_mode_line("S:640x480i-60"), Some((640, 480)));
        assert_eq!(parse_fb_mode_line(""), None);
    }

    #[test]
    fn test_compute_blit_rect_for_ps3_resolutions() {
        // 640x400 DOOM on 1280x720 (720p): height-limited -> 1152x720 centered at x=64
        let r720 = compute_blit_rect(640, 400, 1280, 720, FbdevScaleMode::Auto);
        assert_eq!(
            r720,
            BlitTargetRect {
                dst_x: 64,
                dst_y: 0,
                dst_w: 1152,
                dst_h: 720
            }
        );

        // 640x400 on 1280x720 in 1x mode -> centered 640x400
        let r1x = compute_blit_rect(640, 400, 1280, 720, FbdevScaleMode::OneToOne);
        assert_eq!(
            r1x,
            BlitTargetRect {
                dst_x: 320,
                dst_y: 160,
                dst_w: 640,
                dst_h: 400
            }
        );

        // 640x400 on 640x480 (480p) -> 640x400 centered at y=40
        let r480 = compute_blit_rect(640, 400, 640, 480, FbdevScaleMode::Auto);
        assert_eq!(
            r480,
            BlitTargetRect {
                dst_x: 0,
                dst_y: 40,
                dst_w: 640,
                dst_h: 400
            }
        );
    }

    #[test]
    fn test_16bpp_24bpp_and_one_to_one_crop_blits() {
        // 16-bpp RGB565: pure red (0xFFFF0000) -> 0xF800, pure green -> 0x07E0, pure blue -> 0x001F
        let src = [0xFFFF_0000u32, 0xFF00_FF00, 0xFF00_00FF];
        let geom16 = FbdevGeometry {
            width: 3,
            height: 1,
            stride_bytes: 6,
            bits_per_pixel: 16,
        };
        let mut fb16 = vec![0u8; 6];
        let mut scratch = Vec::new();
        blit_argb32_to_fb(
            &src,
            3,
            1,
            &mut fb16,
            geom16,
            FbdevScaleMode::OneToOne,
            &mut scratch,
        );
        let px16: Vec<u16> = fb16
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_ne_bytes)
            .collect();
        assert_eq!(px16, vec![0xF800, 0x07E0, 0x001F]);

        // 24-bpp RGB888: pure red 0xFFFF0000
        let geom24 = FbdevGeometry {
            width: 1,
            height: 1,
            stride_bytes: 3,
            bits_per_pixel: 24,
        };
        let mut fb24 = vec![0u8; 3];
        blit_argb32_to_fb(
            &[0xFF12_3456],
            1,
            1,
            &mut fb24,
            geom24,
            FbdevScaleMode::OneToOne,
            &mut scratch,
        );
        #[cfg(target_endian = "little")]
        assert_eq!(fb24, vec![0x56, 0x34, 0x12]);
        #[cfg(target_endian = "big")]
        assert_eq!(fb24, vec![0x12, 0x34, 0x56]);

        // OneToOne when src (4x2) > fb (2x1) must crop 1:1 (center pixels), not downscale.
        let src_big = [
            0xFF00_0001u32,
            0xFF00_0002,
            0xFF00_0003,
            0xFF00_0004,
            0xFF00_0005,
            0xFF00_0006,
            0xFF00_0007,
            0xFF00_0008,
        ];
        let geom_small = FbdevGeometry {
            width: 2,
            height: 1,
            stride_bytes: 8,
            bits_per_pixel: 32,
        };
        let mut fb_small = vec![0u8; 8];
        blit_argb32_to_fb(
            &src_big,
            4,
            2,
            &mut fb_small,
            geom_small,
            FbdevScaleMode::OneToOne,
            &mut scratch,
        );
        let px_small: Vec<u32> = fb_small
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_ne_bytes)
            .collect();
        // src_x0 = (4-2)/2 = 1, src_y0 = (2-1)/2 = 0 -> pixels at (1,0) and (2,0)
        assert_eq!(px_small, vec![0xFF00_0002, 0xFF00_0003]);
    }

    #[test]
    fn test_open_with_geometry_rejects_short_file_and_drops_cleanly() -> io::Result<()> {
        let tmp =
            std::env::temp_dir().join(format!("ristretto-fbdev-short-{}.bin", std::process::id()));
        std::fs::write(&tmp, [0u8; 8])?;
        let geom = FbdevGeometry {
            width: 16,
            height: 8,
            stride_bytes: 16 * 4,
            bits_per_pixel: 32,
        };
        // Short regular file must return InvalidInput instead of mapping past EOF (SIGBUS).
        let err = FbdevDisplayBackend::open_with_geometry(&tmp, geom, FbdevScaleMode::Auto, false)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Unsupported bpp (8-bpp) must also be rejected cleanly.
        let bad_bpp = FbdevGeometry {
            width: 4,
            height: 2,
            stride_bytes: 4,
            bits_per_pixel: 8,
        };
        let err_bpp =
            FbdevDisplayBackend::open_with_geometry(&tmp, bad_bpp, FbdevScaleMode::Auto, false)
                .unwrap_err();
        assert_eq!(err_bpp.kind(), io::ErrorKind::InvalidInput);

        // Properly sized file opens and breaks all Arc cycles on Drop.
        std::fs::write(&tmp, vec![0u8; geom.byte_len()])?;
        let backend =
            FbdevDisplayBackend::open_with_geometry(&tmp, geom, FbdevScaleMode::Auto, false)?;
        let weak_vb = Arc::downgrade(backend.virtual_backend());
        let weak_pres = Arc::downgrade(&backend.presenter);
        drop(backend);
        assert!(
            weak_vb.upgrade().is_none(),
            "VirtualDisplayBackend leaked via flush_callback Arc cycle"
        );
        assert!(
            weak_pres.upgrade().is_none(),
            "FbPresentState leaked via flush_callback Arc cycle"
        );
        let _ = std::fs::remove_file(&tmp);
        Ok(())
    }

    #[test]
    fn test_scale_row_2x_and_fbdev_file_blit() -> io::Result<()> {
        let src = [
            0xFF11_2233u32,
            0xFF44_5566,
            0xFF77_8899,
            0xFFAA_BBCC,
            0xFFDD_EEFF,
        ];
        let mut dst = [0u32; 10];
        scale_row_2x_u32(&src, &mut dst);
        assert_eq!(
            dst,
            [
                0xFF11_2233,
                0xFF11_2233,
                0xFF44_5566,
                0xFF44_5566,
                0xFF77_8899,
                0xFF77_8899,
                0xFFAA_BBCC,
                0xFFAA_BBCC,
                0xFFDD_EEFF,
                0xFFDD_EEFF
            ]
        );

        // End-to-end test against a synthetic backing file acting as `/dev/fb0`.
        let tmp =
            std::env::temp_dir().join(format!("ristretto-fbdev-test-{}.bin", std::process::id()));
        let geom = FbdevGeometry {
            width: 16,
            height: 8,
            stride_bytes: 16 * 4,
            bits_per_pixel: 32,
        };
        std::fs::write(&tmp, vec![0u8; geom.byte_len()])?;
        let backend =
            FbdevDisplayBackend::open_with_geometry(&tmp, geom, FbdevScaleMode::Auto, false)?;
        let win = backend
            .create_window(WindowConfig {
                width: 8,
                height: 4,
                ..WindowConfig::default()
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        backend.with_surface_mut(win, &mut |px, _w, _h| {
            px.fill(0xFF12_3456);
        });
        backend
            .set_visible(win, true)
            .map_err(|e| io::Error::other(e.to_string()))?;
        backend.flush(Some(win));

        let raw = std::fs::read(&tmp)?;
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(raw.len(), geom.byte_len());
        let first_px = raw.first_chunk::<4>().copied().map(u32::from_ne_bytes);
        assert_eq!(first_px, Some(0xFF12_3456));
        Ok(())
    }

    #[test]
    fn test_validate_probed_screeninfo_xoffset_and_reject_non_fbdev_char_device() {
        // Horizontally panned 1280x720 viewport inside 2560x720 virtual framebuffer (xoffset=1280):
        // last visible byte is 5120 + 719 * 10240 + 5120 == 7_372_800 == smem_len.
        let var = FbVarScreenInfo {
            xres: 1280,
            yres: 720,
            xres_virtual: 2560,
            yres_virtual: 720,
            xoffset: 1280,
            yoffset: 0,
            bits_per_pixel: 32,
            red: FbBitfield {
                offset: 16,
                length: 8,
                msb_right: 0,
            },
            green: FbBitfield {
                offset: 8,
                length: 8,
                msb_right: 0,
            },
            blue: FbBitfield {
                offset: 0,
                length: 8,
                msb_right: 0,
            },
            ..FbVarScreenInfo::default()
        };
        let fix = FbFixScreenInfo {
            smem_start: 0x1000_1000,
            smem_len: 2560 * 720 * 4,
            fb_type: FB_TYPE_PACKED_PIXELS,
            visual: FB_VISUAL_TRUECOLOR,
            line_length: 2560 * 4,
            ..FbFixScreenInfo::default()
        };
        match validate_probed_screeninfo_with_page_size(&var, &fix, 65_536) {
            IoctlProbe::Supported(info) => {
                assert_eq!(info.viewport_offset, 1280 * 4);
                assert_eq!(info.viewport_len, 719 * (2560 * 4) + 1280 * 4);
                assert_eq!(info.viewport_offset + info.viewport_len, info.smem_len);
                assert_eq!(info.smem_page_offset, 0x1000);
            }
            IoctlProbe::Unsupported(msg) => panic!("expected Supported, got Unsupported({msg})"),
            IoctlProbe::Unavailable => panic!("expected Supported, got Unavailable"),
        }

        // PseudoColor visual must return Unsupported (never fall back to sysfs or bypass mmap).
        let pseudo_fix = FbFixScreenInfo {
            visual: 3, // FB_VISUAL_PSEUDOCOLOR
            ..fix
        };
        assert!(matches!(
            validate_probed_screeninfo(&var, &pseudo_fix),
            IoctlProbe::Unsupported(_)
        ));

        // Non-fbdev character device (/dev/null) must be rejected instead of mmap'd unvalidated.
        let geom = FbdevGeometry {
            width: 16,
            height: 8,
            stride_bytes: 16 * 4,
            bits_per_pixel: 32,
        };
        let err = FbdevDisplayBackend::open_with_geometry(
            Path::new("/dev/null"),
            geom,
            FbdevScaleMode::Auto,
            false,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn test_zero_visible_rows_preserves_offscreen_columns_and_hidden_window_not_blitted()
    -> io::Result<()> {
        // Horizontal virtual stride = 8 bytes (2 px), visible width = 1 px (4 bytes), height = 2.
        let geom = FbdevGeometry {
            width: 1,
            height: 2,
            stride_bytes: 8,
            bits_per_pixel: 32,
        };
        let mut buf = [0xAAu8; 16];
        zero_visible_rows(&mut buf, geom, 4);
        assert_eq!(
            buf,
            [
                0, 0, 0, 0, 0xAA, 0xAA, 0xAA, 0xAA, 0, 0, 0, 0, 0xAA, 0xAA, 0xAA, 0xAA
            ]
        );

        // Flushing a hidden window must not draw onto the backing file.
        let tmp =
            std::env::temp_dir().join(format!("ristretto-fbdev-hidden-{}.bin", std::process::id()));
        let file_geom = FbdevGeometry {
            width: 4,
            height: 2,
            stride_bytes: 16,
            bits_per_pixel: 32,
        };
        std::fs::write(&tmp, vec![0u8; file_geom.byte_len()])?;
        let backend = FbdevDisplayBackend::open_with_geometry(
            &tmp,
            file_geom,
            FbdevScaleMode::OneToOne,
            false,
        )?;
        let win = backend
            .create_window(WindowConfig {
                width: 4,
                height: 2,
                visible: false,
                ..WindowConfig::default()
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        backend.with_surface_mut(win, &mut |px, _, _| px.fill(0xFFFF_FFFF));
        backend.flush(Some(win));
        let raw = std::fs::read(&tmp)?;
        let _ = std::fs::remove_file(&tmp);
        assert!(raw.iter().all(|&b| b == 0));
        Ok(())
    }

    #[test]
    fn test_ps2_pixel_format_conversions() {
        // Pure red (0xFFFF_0000), green (0xFF00_FF00), blue (0xFF00_00FF).
        let src = [0xFFFF_0000u32, 0xFF00_FF00, 0xFF00_00FF];

        let mut xrgb = [0u8; 12];
        encode_argb32_row_to_fb(&src, &mut xrgb, FbdevPixelFormat::Xrgb8888);
        assert_eq!(
            u32::from_ne_bytes([xrgb[0], xrgb[1], xrgb[2], xrgb[3]]),
            0xFFFF_0000
        );

        let mut abgr = [0u8; 12];
        encode_argb32_row_to_fb(&src, &mut abgr, FbdevPixelFormat::Abgr8888);
        assert_eq!(
            u32::from_ne_bytes([abgr[0], abgr[1], abgr[2], abgr[3]]),
            0xFF00_00FF
        );
        assert_eq!(
            u32::from_ne_bytes([abgr[4], abgr[5], abgr[6], abgr[7]]),
            0xFF00_FF00
        );
        assert_eq!(
            u32::from_ne_bytes([abgr[8], abgr[9], abgr[10], abgr[11]]),
            0xFFFF_0000
        );

        let mut rgb565 = [0u8; 6];
        encode_argb32_row_to_fb(&src, &mut rgb565, FbdevPixelFormat::Rgb565);
        assert_eq!(u16::from_ne_bytes([rgb565[0], rgb565[1]]), 0xF800);
        assert_eq!(u16::from_ne_bytes([rgb565[2], rgb565[3]]), 0x07E0);
        assert_eq!(u16::from_ne_bytes([rgb565[4], rgb565[5]]), 0x001F);

        let mut rgba5551 = [0u8; 6];
        encode_argb32_row_to_fb(&src, &mut rgba5551, FbdevPixelFormat::Rgba5551);
        assert_eq!(u16::from_ne_bytes([rgba5551[0], rgba5551[1]]), 0x801F);
        assert_eq!(u16::from_ne_bytes([rgba5551[2], rgba5551[3]]), 0x83E0);
        assert_eq!(u16::from_ne_bytes([rgba5551[4], rgba5551[5]]), 0xFC00);

        let mut xrgb1555 = [0u8; 6];
        encode_argb32_row_to_fb(&src, &mut xrgb1555, FbdevPixelFormat::Xrgb1555);
        assert_eq!(u16::from_ne_bytes([xrgb1555[0], xrgb1555[1]]), 0x7C00);
        assert_eq!(u16::from_ne_bytes([xrgb1555[2], xrgb1555[3]]), 0x03E0);
        assert_eq!(u16::from_ne_bytes([xrgb1555[4], xrgb1555[5]]), 0x001F);

        // Named format parser aliases and bitfield classifiers.
        assert_eq!(
            FbdevPixelFormat::parse("ps2-32"),
            Some(FbdevPixelFormat::Abgr8888)
        );
        assert_eq!(
            FbdevPixelFormat::parse("ps2-16"),
            Some(FbdevPixelFormat::Rgba5551)
        );
        assert_eq!(
            FbdevPixelFormat::parse("RGB565"),
            Some(FbdevPixelFormat::Rgb565)
        );
        assert_eq!(
            FbdevPixelFormat::parse("xrgb1555"),
            Some(FbdevPixelFormat::Xrgb1555)
        );
        assert_eq!(
            FbdevPixelFormat::parse("xrgb8888"),
            Some(FbdevPixelFormat::Xrgb8888)
        );
        assert_eq!(FbdevPixelFormat::parse("invalid"), None);

        assert_eq!(
            FbdevPixelFormat::from_bitfields(32, 0, 8, 16),
            FbdevPixelFormat::Abgr8888
        );
        assert_eq!(
            FbdevPixelFormat::from_bitfields(16, 0, 5, 10),
            FbdevPixelFormat::Rgba5551
        );
        assert_eq!(
            FbdevPixelFormat::from_bitfields(16, 11, 6, 0),
            FbdevPixelFormat::Rgb565
        );
        assert_eq!(
            FbdevPixelFormat::from_bitfields(16, 10, 5, 0),
            FbdevPixelFormat::Xrgb1555
        );
    }

    #[test]
    fn test_ps2_var_screeninfo_classification() -> io::Result<()> {
        let bf = |offset, length| FbBitfield {
            offset,
            length,
            msb_right: 0,
        };
        let ps2_abgr = FbVarScreenInfo {
            xres: 640,
            yres: 480,
            bits_per_pixel: 32,
            red: bf(0, 8),
            green: bf(8, 8),
            blue: bf(16, 8),
            transp: bf(24, 8),
            ..FbVarScreenInfo::default()
        };
        assert_eq!(
            FbPixelFormat::from_var_screeninfo(&ps2_abgr),
            Some(FbPixelFormat::Abgr8888Native)
        );

        let ps2_rgba5551 = FbVarScreenInfo {
            xres: 640,
            yres: 480,
            bits_per_pixel: 16,
            red: bf(0, 5),
            green: bf(5, 5),
            blue: bf(10, 5),
            transp: bf(15, 1),
            ..FbVarScreenInfo::default()
        };
        assert_eq!(
            FbPixelFormat::from_var_screeninfo(&ps2_rgba5551),
            Some(FbPixelFormat::Rgba5551Native)
        );

        let argb1555 = FbVarScreenInfo {
            xres: 640,
            yres: 480,
            bits_per_pixel: 16,
            red: bf(10, 5),
            green: bf(5, 5),
            blue: bf(0, 5),
            transp: bf(15, 1),
            ..FbVarScreenInfo::default()
        };
        let argb1555_fmt = FbPixelFormat::from_var_screeninfo(&argb1555)
            .ok_or_else(|| io::Error::other("expected ARGB1555 format"))?;
        let mut argb1555_buf = [0u8; 2];
        write_u32_row_to_fb(&[0xFFFF_0000], &mut argb1555_buf, argb1555_fmt);
        assert_eq!(u16::from_ne_bytes(argb1555_buf), 0xFC00);

        let overlapping = FbVarScreenInfo {
            xres: 640,
            yres: 480,
            bits_per_pixel: 16,
            red: bf(8, 5),
            green: bf(5, 5),
            blue: bf(0, 5),
            ..FbVarScreenInfo::default()
        };
        assert_eq!(FbPixelFormat::from_var_screeninfo(&overlapping), None);

        // Unsupported >32-bpp layouts with offsets >= 32 must return None without shift overflow.
        let bpp64 = FbVarScreenInfo {
            xres: 640,
            yres: 480,
            bits_per_pixel: 64,
            red: bf(32, 8),
            green: bf(16, 8),
            blue: bf(0, 8),
            ..FbVarScreenInfo::default()
        };
        assert_eq!(FbPixelFormat::from_var_screeninfo(&bpp64), None);
        Ok(())
    }

    #[test]
    fn test_open_with_format_ps2_rgba5551() -> io::Result<()> {
        let src = [0xFFFF_0000u32, 0xFF00_FF00, 0xFF00_00FF];
        let tmp =
            std::env::temp_dir().join(format!("ristretto-fbdev-ps2-16-{}.bin", std::process::id()));
        let geom16 = FbdevGeometry {
            width: 3,
            height: 1,
            stride_bytes: 6,
            bits_per_pixel: 16,
        };
        std::fs::write(&tmp, vec![0u8; geom16.byte_len()])?;
        assert_eq!(
            FbdevDisplayBackend::open_with_format(
                &tmp,
                geom16,
                FbdevPixelFormat::Abgr8888,
                FbdevScaleMode::OneToOne,
                false,
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidInput
        );
        let backend = FbdevDisplayBackend::open_with_format(
            &tmp,
            geom16,
            FbdevPixelFormat::Rgba5551,
            FbdevScaleMode::OneToOne,
            false,
        )?;
        let win = backend
            .create_window(WindowConfig {
                width: 3,
                height: 1,
                visible: true,
                ..WindowConfig::default()
            })
            .map_err(|e| io::Error::other(e.to_string()))?;
        backend.with_surface_mut(win, &mut |px, _, _| px.copy_from_slice(&src));
        backend.flush(Some(win));
        let raw = std::fs::read(&tmp)?;
        let _ = std::fs::remove_file(&tmp);
        let words: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_ne_bytes)
            .collect();
        assert_eq!(words, vec![0x801F, 0x83E0, 0xFC00]);
        Ok(())
    }
}
