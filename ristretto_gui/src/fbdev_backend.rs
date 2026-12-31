//! Direct Linux framebuffer (`/dev/fb0` / PS3 `ps3fb`) [`DisplayBackend`].
//!
//! Provides zero-swizzle big-endian `0xAARRGGBB` presentation, VMX/AltiVec-accelerated
//! nearest-neighbor scaling, and integrated Linux `evdev` keyboard + `DualShock` 3 / USB gamepad
//! input.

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
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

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
    /// Probes `/sys/class/graphics/<fb>/` (zero `unsafe` ioctls) for resolution, stride, and bpp.
    #[must_use]
    pub fn probe(dev_path: &Path) -> Option<Self> {
        let fb_name = dev_path.file_name()?.to_str()?;
        let sys_dir = Path::new("/sys/class/graphics").join(fb_name);

        let (width, height) = if let Ok(explicit) = std::env::var("RISTRETTO_FBDEV_SIZE") {
            parse_size_pair(&explicit)?
        } else {
            let raw = std::fs::read_to_string(sys_dir.join("virtual_size")).ok()?;
            parse_size_pair(&raw)?
        };
        let bits_per_pixel = std::fs::read_to_string(sys_dir.join("bits_per_pixel"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(32);
        let default_stride = (width as usize).saturating_mul((bits_per_pixel as usize).max(8) / 8);
        let stride_bytes = std::fs::read_to_string(sys_dir.join("stride"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&s| s >= default_stride)
            .unwrap_or(default_stride);

        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            width,
            height,
            stride_bytes,
            bits_per_pixel,
        })
    }

    /// Total mapped framebuffer size in bytes.
    #[must_use]
    pub const fn byte_len(self) -> usize {
        self.stride_bytes.saturating_mul(self.height as usize)
    }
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
    static STATE: AtomicU8 = AtomicU8::new(0);
    let cached = STATE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    const AT_HWCAP: libc::c_ulong = 16;
    const PPC_FEATURE_HAS_ALTIVEC: libc::c_ulong = 0x1000_0000;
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
        // SAFETY: `in_buf` and `out_buf` are 16-byte aligned; `vmrghw` duplicates `[p0, p1]` ->
        // `[p0, p0, p1, p1]` and `vmrglw` duplicates `[p2, p3]` -> `[p2, p2, p3, p3]` in 2 ops!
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
                off = out(reg) _,
                out("v0") _, out("v1") _, out("v2") _,
                options(nostack, preserves_flags),
            );
        }
        *dst_oct = out_buf.0;
    }
    chunks * 4
}

/// Blits an `0xAARRGGBB` source framebuffer into a 32-bpp destination byte buffer (e.g. mmap'd
/// `/dev/fb0`) with zero endian swizzle (native `u32` layout matches `XRGB8888` on both BE & LE).
pub fn blit_argb32_to_fb(
    src_pixels: &[u32],
    src_w: u32,
    src_h: u32,
    fb_bytes: &mut [u8],
    geom: FbdevGeometry,
    mode: FbdevScaleMode,
    row_scratch: &mut Vec<u32>,
) {
    let rect = compute_blit_rect(src_w, src_h, geom.width, geom.height, mode);
    if rect.dst_w == 0 || rect.dst_h == 0 || geom.bits_per_pixel != 32 {
        return;
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = rect.dst_w as usize;
    let dh = rect.dst_h as usize;
    let dx_bytes = (rect.dst_x as usize) * 4;

    if sw == dw && sh == dh {
        // Fast 1:1 zero-scale row copy!
        for y in 0..dh {
            let src_start = y * sw;
            let dst_off = (rect.dst_y as usize + y) * geom.stride_bytes + dx_bytes;
            let row_bytes = dw * 4;
            if let (Some(src_row), Some(dst_slice)) = (
                src_pixels.get(src_start..src_start + dw),
                fb_bytes.get_mut(dst_off..dst_off + row_bytes),
            ) {
                copy_u32_slice_to_bytes(src_row, dst_slice);
            }
        }
        return;
    }

    row_scratch.resize(dw, 0);
    let exact_2x_x = dw == sw * 2;
    let x_map: Vec<usize> = if exact_2x_x {
        Vec::new()
    } else {
        (0..dw).map(|x| (x * sw) / dw).collect()
    };

    let mut last_src_y = usize::MAX;
    for y in 0..dh {
        let src_y = (y * sh) / dh;
        if src_y != last_src_y {
            let src_start = src_y * sw;
            if let Some(src_row) = src_pixels.get(src_start..src_start + sw) {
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
        let dst_off = (rect.dst_y as usize + y) * geom.stride_bytes + dx_bytes;
        let row_bytes = dw * 4;
        if let Some(dst_slice) = fb_bytes.get_mut(dst_off..dst_off + row_bytes) {
            copy_u32_slice_to_bytes(row_scratch, dst_slice);
        }
    }
}

#[inline]
fn copy_u32_slice_to_bytes(src: &[u32], dst: &mut [u8]) {
    let (dst_chunks, _) = dst.as_chunks_mut::<4>();
    for (&px, chunk) in src.iter().zip(dst_chunks.iter_mut()) {
        *chunk = px.to_ne_bytes();
    }
}

enum FbTarget {
    Mmap(memmap2::MmapMut),
    FileFallback { file: File, shadow: Vec<u8> },
}

struct FbPresentState {
    target: FbTarget,
    geom: FbdevGeometry,
    scale_mode: FbdevScaleMode,
    row_scratch: Vec<u32>,
    last_window_dims: Option<(u32, u32)>,
}

impl FbPresentState {
    fn clear_black(&mut self) {
        match &mut self.target {
            FbTarget::Mmap(mmap) => mmap.fill(0),
            FbTarget::FileFallback { file, shadow } => {
                shadow.fill(0);
                let _ = file.write_all_at(shadow, 0);
            }
        }
    }

    fn present(&mut self, pixels: &[u32], width: u32, height: u32) {
        if self.last_window_dims != Some((width, height)) {
            self.clear_black();
            self.last_window_dims = Some((width, height));
        }
        let geom = self.geom;
        let mode = self.scale_mode;
        match &mut self.target {
            FbTarget::Mmap(mmap) => {
                blit_argb32_to_fb(
                    pixels,
                    width,
                    height,
                    mmap.as_mut(),
                    geom,
                    mode,
                    &mut self.row_scratch,
                );
            }
            FbTarget::FileFallback { file, shadow } => {
                blit_argb32_to_fb(
                    pixels,
                    width,
                    height,
                    shadow.as_mut_slice(),
                    geom,
                    mode,
                    &mut self.row_scratch,
                );
                let _ = file.write_all_at(shadow, 0);
            }
        }
    }
}

/// Direct Linux `/dev/fb0` (PS3 `ps3fb`) [`DisplayBackend`] wrapping [`VirtualDisplayBackend`]
/// and an optional [`EvdevReader`] for keyboard + `DualShock` 3 / USB gamepad input.
pub struct FbdevDisplayBackend {
    virtual_backend: Arc<VirtualDisplayBackend>,
    presenter: Arc<Mutex<FbPresentState>>,
    _evdev: Option<EvdevReader>,
    device_path: PathBuf,
}

impl std::fmt::Debug for FbdevDisplayBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FbdevDisplayBackend")
            .field("device_path", &self.device_path)
            .finish_non_exhaustive()
    }
}

impl FbdevDisplayBackend {
    /// Checks whether a usable Linux framebuffer device (default `/dev/fb0`, overridable via
    /// `RISTRETTO_FBDEV_PATH`) exists and is readable/writable.
    #[must_use]
    pub fn is_available() -> bool {
        let path = default_fbdev_path();
        FbdevGeometry::probe(&path).is_some()
            && OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .is_ok()
    }

    /// Opens the default `/dev/fb0` (or `RISTRETTO_FBDEV_PATH`) framebuffer and starts `evdev`
    /// keyboard + `DualShock` 3 gamepad polling.
    ///
    /// # Errors
    /// Returns an I/O error if the framebuffer cannot be probed or opened.
    pub fn open_default() -> io::Result<Arc<Self>> {
        let path = default_fbdev_path();
        let geom = FbdevGeometry::probe(&path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unable to probe fbdev geometry for {}", path.display()),
            )
        })?;
        Self::open_with_geometry(&path, geom, FbdevScaleMode::from_env(), true)
    }

    /// Opens a framebuffer device or backing file with explicit geometry (also used for tests).
    ///
    /// # Errors
    /// Returns an I/O error if `path` cannot be opened.
    pub fn open_with_geometry(
        path: &Path,
        geom: FbdevGeometry,
        scale_mode: FbdevScaleMode,
        enable_evdev: bool,
    ) -> io::Result<Arc<Self>> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let byte_len = geom.byte_len();
        #[expect(
            unsafe_code,
            reason = "mmap Linux /dev/fb0 framebuffer for zero-copy presentation"
        )]
        // SAFETY: `file` is a valid open framebuffer/backing file descriptor sized to `byte_len`,
        // and all reads/writes to the mapping are serialized behind `FbPresentState`'s mutex.
        let target = match unsafe { memmap2::MmapOptions::new().len(byte_len).map_mut(&file) } {
            Ok(mmap) => FbTarget::Mmap(mmap),
            Err(_) => FbTarget::FileFallback {
                file,
                shadow: vec![0u8; byte_len],
            },
        };

        let virtual_backend = Arc::new(VirtualDisplayBackend::new(geom.width, geom.height));
        let presenter = Arc::new(Mutex::new(FbPresentState {
            target,
            geom,
            scale_mode,
            row_scratch: Vec::new(),
            last_window_dims: None,
        }));
        presenter.lock().clear_black();

        let vb_cb = Arc::clone(&virtual_backend);
        let pres_cb = Arc::clone(&presenter);
        virtual_backend.set_flush_callback(Arc::new(move |win_opt| {
            let target_win = win_opt.or_else(|| {
                vb_cb
                    .all_window_snapshots()
                    .into_iter()
                    .rev()
                    .find(|w| w.visible)
                    .map(|w| w.id)
            });
            if let Some(wid) = target_win {
                vb_cb.with_surface(wid, &mut |pixels, w, h| {
                    pres_cb.lock().present(pixels, w, h);
                });
            }
        }));

        let evdev = enable_evdev.then(|| EvdevReader::spawn(Arc::clone(&virtual_backend)));

        Ok(Arc::new(Self {
            virtual_backend,
            presenter,
            _evdev: evdev,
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
        if let Some(wid) = window
            && let Some((w, h, pixels)) = self.virtual_backend.snapshot_window(wid)
        {
            self.presenter.lock().present(&pixels, w, h);
        }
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
}
