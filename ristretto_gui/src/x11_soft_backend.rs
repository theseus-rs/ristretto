//! Pure-Rust lightweight X11 software presentation backend (`x11rb`) for Unix/Linux/PS2/PS3
//! targets without OpenGL/Vulkan acceleration (`xf86-video-fbdev`, `Xvfb`, etc.).
//!
//! Uses `XPutImage` (with automatic 16/24/32-bpp pixel-format negotiation — including PS2 GS
//! `ABGR8888`, `RGB565`, `RGBA5551`, and `XRGB1555` — and byte-order matching so big-endian Xorg
//! on PS3 receives native `0xAARRGGBB` pixels with zero swizzle), pumps X11 keyboard/mouse/window
//! events into [`VirtualDisplayBackend`], and on Linux attaches a gamepad-only `evdev` reader
//! gated on X11 focus for `DualShock` 2/3 / USB gamepad input.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
use crate::evdev_input::EvdevReader;
use crate::keycodes::{linux_key_to_vk, vk, vk_to_x11_keycode};
use crate::virtual_backend::VirtualDisplayBackend;
use ahash::AHashMap;
use parking_lot::Mutex;
use ristretto_types::{
    AudioBridge, ClipboardData, CursorKind, DesktopAction, DisplayBackend, DisplayEvent,
    FileDialogRequest, JsBridge, Modifiers, MouseButton, Rect, Result as RistrettoResult,
    ScreenInfo, SelectedFile, TrayIconConfig, WindowConfig, WindowGeometry, WindowId, WindowState,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask,
    ImageFormat, ImageOrder, PropMode, VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ChannelMask {
    shift: u8,
    bits: u8,
}

impl ChannelMask {
    fn from_mask(mask: u32) -> Option<Self> {
        if mask == 0 {
            return None;
        }
        let shift = u8::try_from(mask.trailing_zeros()).ok()?;
        let shifted = mask >> shift;
        let bits = u8::try_from(shifted.count_ones()).ok()?;
        if bits == 0 || bits > 8 {
            return None;
        }
        let expected = (1u32 << bits) - 1;
        if shifted != expected {
            return None;
        }
        Some(Self { shift, bits })
    }

    #[inline]
    const fn pack(self, value8: u8) -> u32 {
        let scaled = (value8 as u32) >> (8 - self.bits);
        scaled << self.shift
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct X11PixelFormat {
    depth: u8,
    bytes_per_pixel: usize,
    scanline_pad_bytes: usize,
    server_is_be: bool,
    swap_endian_32: bool,
    native_xrgb32: bool,
    alpha_fill_mask: u32,
    red: ChannelMask,
    green: ChannelMask,
    blue: ChannelMask,
}

impl X11PixelFormat {
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors independent fields from X11 Setup/Format/Visualtype wire structs"
    )]
    fn from_wire(
        depth: u8,
        bits_per_pixel: u8,
        scanline_pad: u8,
        server_is_be: bool,
        visual_class: VisualClass,
        red_mask: u32,
        green_mask: u32,
        blue_mask: u32,
    ) -> Result<Self, String> {
        if visual_class != VisualClass::TRUE_COLOR && visual_class != VisualClass::DIRECT_COLOR {
            return Err(format!(
                "unsupported X11 visual class {visual_class:?} (requires TrueColor or DirectColor)"
            ));
        }
        let (bytes_per_pixel, valid_bpp_mask) = match bits_per_pixel {
            16 => (2, 0x0000_FFFFu32),
            24 => (3, 0x00FF_FFFFu32),
            32 => (4, 0xFFFF_FFFFu32),
            other => {
                return Err(format!(
                    "unsupported X11 pixmap bits_per_pixel {other} for depth {depth}"
                ));
            }
        };
        if depth == 0 || depth > bits_per_pixel {
            return Err(format!(
                "invalid X11 depth {depth} for bits_per_pixel {bits_per_pixel}"
            ));
        }
        let scanline_pad_bytes = match scanline_pad {
            8 => 1,
            16 => 2,
            32 => 4,
            other => {
                return Err(format!("unsupported X11 scanline_pad {other} bits"));
            }
        };
        if ((red_mask | green_mask | blue_mask) & !valid_bpp_mask) != 0 {
            return Err(format!(
                "X11 channel masks ({red_mask:#x}, {green_mask:#x}, {blue_mask:#x}) exceed {bits_per_pixel}-bpp range"
            ));
        }
        if (red_mask & green_mask) != 0
            || (red_mask & blue_mask) != 0
            || (green_mask & blue_mask) != 0
        {
            return Err(format!(
                "overlapping X11 channel masks ({red_mask:#x}, {green_mask:#x}, {blue_mask:#x})"
            ));
        }
        let red = ChannelMask::from_mask(red_mask)
            .ok_or_else(|| format!("invalid X11 red_mask {red_mask:#x}"))?;
        let green = ChannelMask::from_mask(green_mask)
            .ok_or_else(|| format!("invalid X11 green_mask {green_mask:#x}"))?;
        let blue = ChannelMask::from_mask(blue_mask)
            .ok_or_else(|| format!("invalid X11 blue_mask {blue_mask:#x}"))?;
        let rgb_bits = red
            .bits
            .saturating_add(green.bits)
            .saturating_add(blue.bits);
        if rgb_bits > depth {
            return Err(format!(
                "X11 channel bit total ({rgb_bits}) exceeds visual depth {depth}"
            ));
        }
        // When visual depth includes alpha bit(s) beyond RGB (e.g., 32-depth ABGR8888 or
        // 16-depth PS2 GS RGBA5551), fill the remaining in-bpp bit(s) with opaque 1s.
        let alpha_fill_mask = if rgb_bits < depth {
            valid_bpp_mask & !(red_mask | green_mask | blue_mask)
        } else {
            0
        };
        let swap_endian_32 = server_is_be != cfg!(target_endian = "big");
        let native_xrgb32 = bits_per_pixel == 32
            && alpha_fill_mask == 0
            && red_mask == 0x00FF_0000
            && green_mask == 0x0000_FF00
            && blue_mask == 0x0000_00FF;
        Ok(Self {
            depth,
            bytes_per_pixel,
            scanline_pad_bytes,
            server_is_be,
            swap_endian_32,
            native_xrgb32,
            alpha_fill_mask,
            red,
            green,
            blue,
        })
    }

    fn padded_row_bytes(self, width: usize) -> Option<usize> {
        let raw = width.checked_mul(self.bytes_per_pixel)?;
        let rem = raw % self.scanline_pad_bytes;
        if rem == 0 {
            Some(raw)
        } else {
            raw.checked_add(self.scanline_pad_bytes - rem)
        }
    }
}

/// Computes `PutImage` `(x0, y0, tile_w, rows)` chunks bounded by `max_request_bytes`.
fn plan_put_image_chunks(
    width: usize,
    height: usize,
    fmt: X11PixelFormat,
    max_request_bytes: usize,
) -> Vec<(usize, usize, usize, usize)> {
    let mut chunks = Vec::new();
    if width == 0 || height == 0 {
        return chunks;
    }
    // Reserve space for the 24/28-byte PutImage header plus 4-byte wire padding.
    let max_payload = max_request_bytes.saturating_sub(64).min(192 * 1024);
    let min_unit = fmt.bytes_per_pixel.max(fmt.scanline_pad_bytes);
    if max_payload < min_unit {
        return chunks;
    }
    let Some(full_row_bytes) = fmt.padded_row_bytes(width) else {
        return chunks;
    };
    if full_row_bytes <= max_payload {
        let max_rows = (max_payload / full_row_bytes).clamp(1, height);
        let mut y = 0usize;
        while y < height {
            let rows = (height - y).min(max_rows);
            chunks.push((0, y, width, rows));
            y += rows;
        }
    } else {
        // Ultra-wide window on a small `maximum_request_bytes` server: tile horizontally per row.
        let aligned_budget = (max_payload / fmt.scanline_pad_bytes) * fmt.scanline_pad_bytes;
        let max_tile_w = (aligned_budget / fmt.bytes_per_pixel).max(1);
        for y in 0..height {
            let mut x = 0usize;
            while x < width {
                let tile_w = (width - x).min(max_tile_w);
                chunks.push((x, y, tile_w, 1));
                x += tile_w;
            }
        }
    }
    chunks
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure scanline encoder keeps tile coordinates and scratch buffer explicit"
)]
fn encode_x11_tile(
    pixels: &[u32],
    src_w: usize,
    x0: usize,
    y0: usize,
    tile_w: usize,
    rows: usize,
    fmt: X11PixelFormat,
    out: &mut Vec<u8>,
) -> Option<usize> {
    let row_bytes = fmt.padded_row_bytes(tile_w)?;
    let total_bytes = row_bytes.checked_mul(rows)?;
    out.resize(total_bytes, 0);

    // Fast path for full-width native 32-bpp XRGB8888 rows.
    if fmt.native_xrgb32 && x0 == 0 && tile_w == src_w && row_bytes == tile_w * 4 {
        let start = y0.checked_mul(src_w)?;
        let count = rows.checked_mul(src_w)?;
        let px_slice = pixels.get(start..start.checked_add(count)?)?;
        let (dst_chunks, _) = out.as_chunks_mut::<4>();
        if fmt.swap_endian_32 {
            for (&px, dst) in px_slice.iter().zip(dst_chunks.iter_mut()) {
                *dst = px.swap_bytes().to_ne_bytes();
            }
        } else {
            for (&px, dst) in px_slice.iter().zip(dst_chunks.iter_mut()) {
                *dst = px.to_ne_bytes();
            }
        }
        return Some(total_bytes);
    }

    let raw_row_bytes = tile_w.checked_mul(fmt.bytes_per_pixel)?;
    for r in 0..rows {
        let src_start = (y0 + r).checked_mul(src_w)?.checked_add(x0)?;
        let src_row = pixels.get(src_start..src_start.checked_add(tile_w)?)?;
        let dst_start = r.checked_mul(row_bytes)?;
        let dst_row = out.get_mut(dst_start..dst_start.checked_add(row_bytes)?)?;
        let (pixel_bytes, pad_bytes) = dst_row.split_at_mut(raw_row_bytes);
        match fmt.bytes_per_pixel {
            4 => {
                let (dst_chunks, _) = pixel_bytes.as_chunks_mut::<4>();
                for (&px, dst) in src_row.iter().zip(dst_chunks.iter_mut()) {
                    let packed = if fmt.native_xrgb32 {
                        px
                    } else {
                        let rv = ((px >> 16) & 0xFF) as u8;
                        let gv = ((px >> 8) & 0xFF) as u8;
                        let bv = (px & 0xFF) as u8;
                        fmt.red.pack(rv)
                            | fmt.green.pack(gv)
                            | fmt.blue.pack(bv)
                            | fmt.alpha_fill_mask
                    };
                    *dst = if fmt.server_is_be {
                        packed.to_be_bytes()
                    } else {
                        packed.to_le_bytes()
                    };
                }
            }
            3 => {
                let (dst_chunks, _) = pixel_bytes.as_chunks_mut::<3>();
                for (&px, dst) in src_row.iter().zip(dst_chunks.iter_mut()) {
                    let rv = ((px >> 16) & 0xFF) as u8;
                    let gv = ((px >> 8) & 0xFF) as u8;
                    let bv = (px & 0xFF) as u8;
                    let packed = fmt.red.pack(rv)
                        | fmt.green.pack(gv)
                        | fmt.blue.pack(bv)
                        | fmt.alpha_fill_mask;
                    let b0 = (packed & 0xFF) as u8;
                    let b1 = ((packed >> 8) & 0xFF) as u8;
                    let b2 = ((packed >> 16) & 0xFF) as u8;
                    *dst = if fmt.server_is_be {
                        [b2, b1, b0]
                    } else {
                        [b0, b1, b2]
                    };
                }
            }
            2 => {
                let (dst_chunks, _) = pixel_bytes.as_chunks_mut::<2>();
                for (&px, dst) in src_row.iter().zip(dst_chunks.iter_mut()) {
                    let rv = ((px >> 16) & 0xFF) as u8;
                    let gv = ((px >> 8) & 0xFF) as u8;
                    let bv = (px & 0xFF) as u8;
                    let packed = u16::try_from(
                        fmt.red.pack(rv)
                            | fmt.green.pack(gv)
                            | fmt.blue.pack(bv)
                            | fmt.alpha_fill_mask,
                    )
                    .unwrap_or(0);
                    *dst = if fmt.server_is_be {
                        packed.to_be_bytes()
                    } else {
                        packed.to_le_bytes()
                    };
                }
            }
            _ => return None,
        }
        pad_bytes.fill(0);
    }
    Some(total_bytes)
}

struct X11WindowRecord {
    xid: u32,
    gc: u32,
    width: u16,
    height: u16,
    mapped: bool,
}

struct X11ClientState {
    conn: RustConnection,
    screen_num: usize,
    root: u32,
    pixel_format: X11PixelFormat,
    wm_protocols: u32,
    wm_delete_window: u32,
    windows: AHashMap<WindowId, X11WindowRecord>,
    xid_to_wid: AHashMap<u32, WindowId>,
    pixel_scratch: Vec<u8>,
}

impl X11ClientState {
    fn connect() -> Result<(Self, u32, u32), String> {
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .ok_or_else(|| "missing X11 default screen".to_owned())?;
        let root = screen.root;
        let root_depth = screen.root_depth;
        let root_visual = screen.root_visual;
        let screen_w = u32::from(screen.width_in_pixels);
        let screen_h = u32::from(screen.height_in_pixels);
        let server_is_be = setup.image_byte_order == ImageOrder::MSB_FIRST;

        let pixmap_fmt = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == root_depth)
            .ok_or_else(|| format!("missing X11 pixmap format for root depth {root_depth}"))?;
        let visual = screen
            .allowed_depths
            .iter()
            .find(|d| d.depth == root_depth)
            .and_then(|d| d.visuals.iter().find(|v| v.visual_id == root_visual))
            .ok_or_else(|| format!("missing X11 visual {root_visual:#x} for depth {root_depth}"))?;
        let pixel_format = X11PixelFormat::from_wire(
            root_depth,
            pixmap_fmt.bits_per_pixel,
            pixmap_fmt.scanline_pad,
            server_is_be,
            visual.class,
            visual.red_mask,
            visual.green_mask,
            visual.blue_mask,
        )?;

        let wm_protocols = conn
            .intern_atom(false, b"WM_PROTOCOLS")
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.atom);
        let wm_delete_window = conn
            .intern_atom(false, b"WM_DELETE_WINDOW")
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.atom);

        Ok((
            Self {
                conn,
                screen_num,
                root,
                pixel_format,
                wm_protocols,
                wm_delete_window,
                windows: AHashMap::new(),
                xid_to_wid: AHashMap::new(),
                pixel_scratch: Vec::new(),
            },
            screen_w,
            screen_h,
        ))
    }

    fn ensure_window(&mut self, wid: WindowId, w: u32, h: u32, title: &str) -> Option<u32> {
        let width = u16::try_from(w.clamp(1, u32::from(u16::MAX))).unwrap_or(640);
        let height = u16::try_from(h.clamp(1, u32::from(u16::MAX))).unwrap_or(400);
        if let Some(rec) = self.windows.get_mut(&wid) {
            if rec.width != width || rec.height != height {
                let _ = self.conn.configure_window(
                    rec.xid,
                    &ConfigureWindowAux::new()
                        .width(u32::from(width))
                        .height(u32::from(height)),
                );
                rec.width = width;
                rec.height = height;
            }
            if !rec.mapped {
                let _ = self.conn.map_window(rec.xid);
                rec.mapped = true;
            }
            return Some(rec.xid);
        }

        let xid = self.conn.generate_id().ok()?;
        let gc = self.conn.generate_id().ok()?;
        let mask = EventMask::EXPOSURE
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::FOCUS_CHANGE;
        let root_visual = self.conn.setup().roots.get(self.screen_num)?.root_visual;
        let _ = self.conn.create_window(
            self.pixel_format.depth,
            xid,
            self.root,
            0,
            0,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            root_visual,
            &CreateWindowAux::new().event_mask(mask),
        );
        let _ = self.conn.create_gc(gc, xid, &CreateGCAux::new());
        if !title.is_empty() {
            let _ = self.conn.change_property8(
                PropMode::REPLACE,
                xid,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            );
        }
        if self.wm_protocols != 0 && self.wm_delete_window != 0 {
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                xid,
                self.wm_protocols,
                AtomEnum::ATOM,
                &[self.wm_delete_window],
            );
        }
        let _ = self.conn.map_window(xid);
        let _ = self.conn.flush();
        self.windows.insert(
            wid,
            X11WindowRecord {
                xid,
                gc,
                width,
                height,
                mapped: true,
            },
        );
        self.xid_to_wid.insert(xid, wid);
        Some(xid)
    }

    fn present_window(&mut self, wid: WindowId, w: u32, h: u32, pixels: &[u32], title: &str) {
        if self.ensure_window(wid, w, h, title).is_none() {
            return;
        }
        self.blit_mapped_window(wid, w, h, pixels);
    }

    fn present_if_mapped(&mut self, wid: WindowId, w: u32, h: u32, pixels: &[u32]) {
        if self.windows.get(&wid).is_some_and(|rec| rec.mapped) {
            self.blit_mapped_window(wid, w, h, pixels);
        }
    }

    fn blit_mapped_window(&mut self, wid: WindowId, w: u32, h: u32, pixels: &[u32]) {
        let Ok(src_w) = usize::try_from(w) else {
            return;
        };
        let Ok(src_h) = usize::try_from(h) else {
            return;
        };
        let Some(expected_pixels) = src_w.checked_mul(src_h) else {
            return;
        };
        if expected_pixels == 0 || pixels.len() < expected_pixels {
            return;
        }
        let Some(rec) = self.windows.get(&wid) else {
            return;
        };
        if !rec.mapped {
            return;
        }
        let xid = rec.xid;
        let gc = rec.gc;
        // X11 `PutImage` coordinates use `i16` (`dst_x`/`dst_y`) and `u16` (`width`/`height`).
        let max_coord = usize::try_from(i16::MAX).unwrap_or(32_767);
        let draw_w = src_w.min(max_coord);
        let draw_h = src_h.min(max_coord);
        let max_req_bytes = self.conn.maximum_request_bytes();
        let chunks = plan_put_image_chunks(draw_w, draw_h, self.pixel_format, max_req_bytes);

        for (x0, y0, tile_w, rows) in chunks {
            let Some(byte_len) = encode_x11_tile(
                pixels,
                src_w,
                x0,
                y0,
                tile_w,
                rows,
                self.pixel_format,
                &mut self.pixel_scratch,
            ) else {
                break;
            };
            let Some(chunk_bytes) = self.pixel_scratch.get(..byte_len) else {
                break;
            };
            let Ok(w_u16) = u16::try_from(tile_w) else {
                break;
            };
            let Ok(h_u16) = u16::try_from(rows) else {
                break;
            };
            let Ok(dst_x) = i16::try_from(x0) else {
                break;
            };
            let Ok(dst_y) = i16::try_from(y0) else {
                break;
            };
            let _ = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                xid,
                gc,
                w_u16,
                h_u16,
                dst_x,
                dst_y,
                0,
                self.pixel_format.depth,
                chunk_bytes,
            );
        }
        let _ = self.conn.flush();
    }
}

/// Pure-Rust X11 software [`DisplayBackend`] (`x11rb` + `XPutImage`).
pub struct X11SoftDisplayBackend {
    stop: Arc<AtomicBool>,
    has_focus: Arc<AtomicBool>,
    focused_x11_window: Arc<Mutex<Option<WindowId>>>,
    event_thread: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    evdev: Option<EvdevReader>,
    virtual_backend: Arc<VirtualDisplayBackend>,
    state: Arc<Mutex<X11ClientState>>,
}

impl std::fmt::Debug for X11SoftDisplayBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11SoftDisplayBackend")
            .finish_non_exhaustive()
    }
}

impl Drop for X11SoftDisplayBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.event_thread.take() {
            let _ = handle.join();
        }
        #[cfg(target_os = "linux")]
        {
            self.evdev = None;
        }
    }
}

impl X11SoftDisplayBackend {
    /// Connects to the X11 server named by `DISPLAY` and starts the event pump (plus a focused
    /// gamepad-only `evdev` reader on Linux).
    ///
    /// # Errors
    /// Returns an error if connecting to the X11 display fails or if the root visual/pixmap format
    /// is unsupported.
    pub fn connect() -> Result<Arc<Self>, String> {
        let (client, sw, sh) = X11ClientState::connect()?;
        let virtual_backend = Arc::new(VirtualDisplayBackend::new(sw, sh));
        let state = Arc::new(Mutex::new(client));
        let stop = Arc::new(AtomicBool::new(false));
        let has_focus = Arc::new(AtomicBool::new(false));
        let focused_x11_window = Arc::new(Mutex::new(None));

        // Capture Weak references so `virtual_backend -> flush_callback` never forms an Arc cycle
        // that would leak the X11 connection socket FD on Drop.
        let vb_cb = Arc::downgrade(&virtual_backend);
        let st_cb = Arc::downgrade(&state);
        virtual_backend.set_flush_callback(Arc::new(move |win_opt| {
            let (Some(vb), Some(st)) = (vb_cb.upgrade(), st_cb.upgrade()) else {
                return;
            };
            let snapshots = vb.all_window_snapshots();
            let target = match win_opt {
                Some(wid) => snapshots.into_iter().find(|w| w.id == wid && w.visible),
                None => snapshots.into_iter().rev().find(|w| w.visible),
            };
            if let Some(snap) = target {
                let wid = snap.id;
                let title = snap.title;
                vb.with_visible_surface(wid, &mut |pixels, w, h| {
                    st.lock().present_window(wid, w, h, pixels, &title);
                });
            }
        }));

        let vb_ev = Arc::clone(&virtual_backend);
        let st_ev = Arc::clone(&state);
        let stop_ev = Arc::clone(&stop);
        let focus_ev = Arc::clone(&has_focus);
        let focused_win_ev = Arc::clone(&focused_x11_window);
        let event_thread = thread::Builder::new()
            .name("ristretto-x11-soft".to_owned())
            .spawn(move || pump_x11_events(&vb_ev, &st_ev, &stop_ev, &focus_ev, &focused_win_ev))
            .ok();

        // On Linux, attach a gamepad-only evdev reader gated on X11 window focus so keyboards are
        // never double-delivered or read globally while unfocused.
        #[cfg(target_os = "linux")]
        let evdev = Some(EvdevReader::spawn_gamepad_only(
            Arc::clone(&virtual_backend),
            Arc::clone(&has_focus),
        ));

        Ok(Arc::new(Self {
            stop,
            has_focus,
            focused_x11_window,
            event_thread,
            #[cfg(target_os = "linux")]
            evdev,
            virtual_backend,
            state,
        }))
    }
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(0)
}

fn x11_state_to_modifiers(state: u16) -> Modifiers {
    let mut m = Modifiers::empty();
    if (state & 1) != 0 {
        m |= Modifiers::SHIFT;
    }
    if (state & 2) != 0 {
        m |= Modifiers::CAPS_LOCK;
    }
    if (state & 4) != 0 {
        m |= Modifiers::CTRL;
    }
    if (state & 8) != 0 {
        m |= Modifiers::ALT;
    }
    if (state & 64) != 0 {
        m |= Modifiers::META;
    }
    if (state & 256) != 0 {
        m |= Modifiers::BUTTON1;
    }
    if (state & 512) != 0 {
        m |= Modifiers::BUTTON2;
    }
    if (state & 1024) != 0 {
        m |= Modifiers::BUTTON3;
    }
    m
}

fn x11_keycode_to_vk(keycode: u8, shift: bool, caps_lock: bool) -> (i32, i32, Option<char>) {
    // Standard Xorg evdev keycodes are `linux_evdev_code + 8`.
    let Some(evdev_code) = u16::from(keycode).checked_sub(8) else {
        return (vk::UNDEFINED, vk::LOCATION_UNKNOWN, None);
    };
    if let Some((vk_code, key_location, ch_lo, ch_hi)) = linux_key_to_vk(evdev_code) {
        let is_ascii_letter = ch_lo.is_some_and(|c| c.is_ascii_lowercase());
        let use_hi = if is_ascii_letter {
            shift ^ caps_lock
        } else {
            shift
        };
        let key_char = if use_hi { ch_hi } else { ch_lo };
        (vk_code, key_location, key_char)
    } else {
        (vk::UNDEFINED, vk::LOCATION_UNKNOWN, None)
    }
}

fn dispatch_x11_key_event(
    vb: &VirtualDisplayBackend,
    wid: WindowId,
    detail: u8,
    state_mask: u16,
    pressed: bool,
    ts: i64,
) {
    let modifiers = x11_state_to_modifiers(state_mask);
    let (vk_code, key_location, key_char) = x11_keycode_to_vk(
        detail,
        modifiers.contains(Modifiers::SHIFT),
        modifiers.contains(Modifiers::CAPS_LOCK),
    );
    let raw_code = vk_to_x11_keycode(vk_code);
    if pressed {
        vb.push_event(DisplayEvent::KeyPressed {
            window: wid,
            key_code: vk_code,
            key_location,
            key_char,
            raw_code,
            modifiers,
            timestamp_ms: ts,
        });
        if let Some(ch) = key_char {
            vb.push_event(DisplayEvent::KeyTyped {
                window: wid,
                ch,
                modifiers,
                timestamp_ms: ts,
            });
        }
    } else {
        vb.push_event(DisplayEvent::KeyReleased {
            window: wid,
            key_code: vk_code,
            key_location,
            key_char,
            raw_code,
            modifiers,
            timestamp_ms: ts,
        });
    }
}

fn dispatch_x11_button_event(
    vb: &VirtualDisplayBackend,
    wid: WindowId,
    e: &x11rb::protocol::xproto::ButtonPressEvent,
    pressed: bool,
    ts: i64,
) {
    let button = match e.detail {
        1 => MouseButton::Left,
        2 => MouseButton::Middle,
        3 => MouseButton::Right,
        _ => return,
    };
    let modifiers = x11_state_to_modifiers(u16::from(e.state));
    let x = i32::from(e.event_x);
    let y = i32::from(e.event_y);
    let screen_x = i32::from(e.root_x);
    let screen_y = i32::from(e.root_y);
    let event = if pressed {
        DisplayEvent::MousePressed {
            window: wid,
            x,
            y,
            screen_x,
            screen_y,
            button,
            click_count: 1,
            modifiers,
            timestamp_ms: ts,
        }
    } else {
        DisplayEvent::MouseReleased {
            window: wid,
            x,
            y,
            screen_x,
            screen_y,
            button,
            click_count: 1,
            modifiers,
            timestamp_ms: ts,
        }
    };
    vb.push_event(event);
}

fn set_x11_focus(focused_win: &Mutex<Option<WindowId>>, has_focus: &AtomicBool, wid: WindowId) {
    let mut guard = focused_win.lock();
    *guard = Some(wid);
    has_focus.store(true, Ordering::Release);
}

fn clear_x11_focus_if(
    focused_win: &Mutex<Option<WindowId>>,
    has_focus: &AtomicBool,
    wid: WindowId,
) -> bool {
    let mut guard = focused_win.lock();
    if *guard == Some(wid) {
        *guard = None;
        has_focus.store(false, Ordering::Release);
        true
    } else {
        false
    }
}

fn clear_all_x11_focus(focused_win: &Mutex<Option<WindowId>>, has_focus: &AtomicBool) {
    let mut guard = focused_win.lock();
    *guard = None;
    has_focus.store(false, Ordering::Release);
}

fn handle_x11_focus_in(
    vb: &VirtualDisplayBackend,
    has_focus: &AtomicBool,
    focused_win: &Mutex<Option<WindowId>>,
    wid: WindowId,
) {
    set_x11_focus(focused_win, has_focus, wid);
    let _ = vb.focus_window(wid);
}

fn handle_x11_focus_out(
    vb: &VirtualDisplayBackend,
    has_focus: &AtomicBool,
    focused_win: &Mutex<Option<WindowId>>,
    wid: WindowId,
) {
    let _ = clear_x11_focus_if(focused_win, has_focus, wid);
    vb.unfocus_window(wid);
}

#[expect(
    clippy::too_many_arguments,
    reason = "X11 event dispatcher takes protocol atoms, focus state, and timestamp explicitly"
)]
fn dispatch_x11_event(
    vb: &VirtualDisplayBackend,
    state: &Mutex<X11ClientState>,
    has_focus: &AtomicBool,
    focused_win: &Mutex<Option<WindowId>>,
    wid: WindowId,
    ev: &Event,
    wm_protocols: u32,
    wm_delete: u32,
    ts: i64,
) {
    match ev {
        Event::KeyPress(e) => {
            dispatch_x11_key_event(vb, wid, e.detail, u16::from(e.state), true, ts);
        }
        Event::KeyRelease(e) => {
            dispatch_x11_key_event(vb, wid, e.detail, u16::from(e.state), false, ts);
        }
        Event::ButtonPress(e) => dispatch_x11_button_event(vb, wid, e, true, ts),
        Event::ButtonRelease(e) => dispatch_x11_button_event(vb, wid, e, false, ts),
        Event::MotionNotify(e) => {
            vb.push_event(DisplayEvent::MouseMoved {
                window: wid,
                x: i32::from(e.event_x),
                y: i32::from(e.event_y),
                screen_x: i32::from(e.root_x),
                screen_y: i32::from(e.root_y),
                modifiers: x11_state_to_modifiers(u16::from(e.state)),
                timestamp_ms: ts,
            });
        }
        Event::ConfigureNotify(e) => {
            if e.width > 0 && e.height > 0 {
                let resized = {
                    let mut guard = state.lock();
                    if let Some(rec) = guard.windows.get_mut(&wid) {
                        if rec.width != e.width || rec.height != e.height {
                            rec.width = e.width;
                            rec.height = e.height;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if resized {
                    vb.notify_host_resize(wid, u32::from(e.width), u32::from(e.height), 1.0);
                }
            }
        }
        Event::FocusIn(_) => handle_x11_focus_in(vb, has_focus, focused_win, wid),
        Event::FocusOut(_) => handle_x11_focus_out(vb, has_focus, focused_win, wid),
        Event::ClientMessage(e)
            if wm_protocols != 0
                && wm_delete != 0
                && e.type_ == wm_protocols
                && e.format == 32
                && e.data.as_data32()[0] == wm_delete =>
        {
            vb.push_event(DisplayEvent::WindowCloseRequested { window: wid });
        }
        Event::Expose(_) => {
            vb.with_visible_surface(wid, &mut |pixels, w, h| {
                state.lock().present_if_mapped(wid, w, h, pixels);
            });
        }
        _ => {}
    }
}

fn pump_x11_events(
    vb: &VirtualDisplayBackend,
    state: &Mutex<X11ClientState>,
    stop: &AtomicBool,
    has_focus: &AtomicBool,
    focused_win: &Mutex<Option<WindowId>>,
) {
    while !stop.load(Ordering::Relaxed) {
        let mut drained = Vec::new();
        let mut connection_lost = false;
        {
            let guard = state.lock();
            loop {
                match guard.conn.poll_for_event() {
                    Ok(Some(ev)) => {
                        let wid = match &ev {
                            Event::KeyPress(e) | Event::KeyRelease(e) => {
                                guard.xid_to_wid.get(&e.event).copied()
                            }
                            Event::ButtonPress(e) | Event::ButtonRelease(e) => {
                                guard.xid_to_wid.get(&e.event).copied()
                            }
                            Event::MotionNotify(e) => guard.xid_to_wid.get(&e.event).copied(),
                            Event::ConfigureNotify(e) => guard.xid_to_wid.get(&e.window).copied(),
                            Event::FocusIn(e) | Event::FocusOut(e) => {
                                guard.xid_to_wid.get(&e.event).copied()
                            }
                            Event::ClientMessage(e) => guard.xid_to_wid.get(&e.window).copied(),
                            Event::Expose(e) => guard.xid_to_wid.get(&e.window).copied(),
                            _ => None,
                        };
                        drained.push((wid, ev, guard.wm_protocols, guard.wm_delete_window));
                    }
                    Ok(None) => break,
                    Err(_) => {
                        connection_lost = true;
                        break;
                    }
                }
            }
        }
        if !drained.is_empty() {
            let ts = now_ms();
            for (wid_opt, ev, wm_protocols, wm_delete) in drained {
                if let Some(wid) = wid_opt {
                    dispatch_x11_event(
                        vb,
                        state,
                        has_focus,
                        focused_win,
                        wid,
                        &ev,
                        wm_protocols,
                        wm_delete,
                        ts,
                    );
                }
            }
        }
        if connection_lost {
            clear_all_x11_focus(focused_win, has_focus);
            break;
        }
        thread::sleep(Duration::from_millis(4));
    }
}

impl DisplayBackend for X11SoftDisplayBackend {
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
        let _ = clear_x11_focus_if(&self.focused_x11_window, &self.has_focus, window);
        // Remove from `virtual_backend` first so concurrent `flush` callbacks cannot recreate the
        // X11 window while we tear down its server resources under a single lock acquisition.
        let result = self.virtual_backend.destroy_window(window);
        let mut st = self.state.lock();
        if let Some(rec) = st.windows.remove(&window) {
            st.xid_to_wid.remove(&rec.xid);
            let _ = st.conn.destroy_window(rec.xid);
            let _ = st.conn.free_gc(rec.gc);
            let _ = st.conn.flush();
        }
        result
    }
    fn set_visible(&self, window: WindowId, visible: bool) -> RistrettoResult<()> {
        self.virtual_backend.set_visible(window, visible)?;
        if visible {
            {
                let mut st = self.state.lock();
                let xid_to_map = st.windows.get_mut(&window).and_then(|rec| {
                    if rec.mapped {
                        None
                    } else {
                        rec.mapped = true;
                        Some(rec.xid)
                    }
                });
                if let Some(xid) = xid_to_map {
                    let _ = st.conn.map_window(xid);
                    let _ = st.conn.flush();
                }
            }
            self.flush(Some(window));
        } else {
            let _ = clear_x11_focus_if(&self.focused_x11_window, &self.has_focus, window);
            let mut st = self.state.lock();
            let xid_to_unmap = st.windows.get_mut(&window).and_then(|rec| {
                rec.mapped.then(|| {
                    rec.mapped = false;
                    rec.xid
                })
            });
            if let Some(xid) = xid_to_unmap {
                let _ = st.conn.unmap_window(xid);
                let _ = st.conn.flush();
            }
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
        self.virtual_backend
            .set_bounds(window, x, y, width, height)?;
        let mut st = self.state.lock();
        let cfg = st.windows.get_mut(&window).map(|rec| {
            let w = u16::try_from(width.clamp(1, u32::from(u16::MAX))).unwrap_or(rec.width);
            let h = u16::try_from(height.clamp(1, u32::from(u16::MAX))).unwrap_or(rec.height);
            rec.width = w;
            rec.height = h;
            (rec.xid, w, h)
        });
        if let Some((xid, w, h)) = cfg {
            let _ = st.conn.configure_window(
                xid,
                &ConfigureWindowAux::new()
                    .x(x)
                    .y(y)
                    .width(u32::from(w))
                    .height(u32::from(h)),
            );
            let _ = st.conn.flush();
        }
        Ok(())
    }
    fn geometry(&self, window: WindowId) -> Option<WindowGeometry> {
        self.virtual_backend.geometry(window)
    }
    fn set_title(&self, window: WindowId, title: &str) -> RistrettoResult<()> {
        self.virtual_backend.set_title(window, title)?;
        let st = self.state.lock();
        if let Some(rec) = st.windows.get(&window) {
            let _ = st.conn.change_property8(
                PropMode::REPLACE,
                rec.xid,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            );
            let _ = st.conn.flush();
        }
        Ok(())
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
    fn test_x11_keycode_shift_capslock_and_locations() {
        // X11 keycode = evdev + 8: KEY_A(30)->38, KEY_1(2)->10, KEY_RIGHTSHIFT(54)->62
        assert_eq!(
            x11_keycode_to_vk(38, false, false),
            (vk::A, vk::LOCATION_STANDARD, Some('a'))
        );
        assert_eq!(
            x11_keycode_to_vk(38, true, false),
            (vk::A, vk::LOCATION_STANDARD, Some('A'))
        );
        assert_eq!(
            x11_keycode_to_vk(38, false, true),
            (vk::A, vk::LOCATION_STANDARD, Some('A'))
        );
        assert_eq!(
            x11_keycode_to_vk(38, true, true),
            (vk::A, vk::LOCATION_STANDARD, Some('a'))
        );
        // Shift affects digits/symbols; CapsLock does not.
        assert_eq!(
            x11_keycode_to_vk(10, true, false),
            (vk::KEY_1, vk::LOCATION_STANDARD, Some('!'))
        );
        assert_eq!(
            x11_keycode_to_vk(10, false, true),
            (vk::KEY_1, vk::LOCATION_STANDARD, Some('1'))
        );
        assert_eq!(
            x11_keycode_to_vk(62, false, false),
            (vk::SHIFT, vk::LOCATION_RIGHT, None)
        );
        assert_eq!(
            x11_keycode_to_vk(3, false, false),
            (vk::UNDEFINED, vk::LOCATION_UNKNOWN, None)
        );
    }

    #[test]
    fn test_x11_state_to_modifiers_includes_buttons_and_capslock() {
        let mods = x11_state_to_modifiers(1 | 2 | 4 | 8 | 64 | 256 | 512 | 1024);
        assert!(mods.contains(Modifiers::SHIFT));
        assert!(mods.contains(Modifiers::CAPS_LOCK));
        assert!(mods.contains(Modifiers::CTRL));
        assert!(mods.contains(Modifiers::ALT));
        assert!(mods.contains(Modifiers::META));
        assert!(mods.contains(Modifiers::BUTTON1));
        assert!(mods.contains(Modifiers::BUTTON2));
        assert!(mods.contains(Modifiers::BUTTON3));
    }

    #[test]
    fn test_x11_pixel_format_16bpp_24bpp_and_request_chunking() -> Result<(), String> {
        // Reject unsupported PseudoColor or 8-bpp formats.
        assert!(
            X11PixelFormat::from_wire(8, 8, 8, false, VisualClass::PSEUDO_COLOR, 0, 0, 0).is_err()
        );
        assert!(
            X11PixelFormat::from_wire(8, 8, 8, false, VisualClass::TRUE_COLOR, 0xE0, 0x1C, 0x03)
                .is_err()
        );

        // 16-bpp RGB565 LE with 32-bit scanline pad and odd width=3 -> 6 raw bytes padded to 8.
        let fmt16 = X11PixelFormat::from_wire(
            16,
            16,
            32,
            false,
            VisualClass::TRUE_COLOR,
            0xF800,
            0x07E0,
            0x001F,
        )?;
        let mut scratch = Vec::new();
        let pixels = [0xFFFF_0000u32, 0xFF00_FF00, 0xFF00_00FF];
        let len = encode_x11_tile(&pixels, 3, 0, 0, 3, 1, fmt16, &mut scratch)
            .ok_or_else(|| "encode_x11_tile failed".to_owned())?;
        assert_eq!(len, 8);
        assert_eq!(
            scratch,
            vec![0x00, 0xF8, 0xE0, 0x07, 0x1F, 0x00, 0x00, 0x00]
        );

        // 24-bpp RGB888 BE with 32-bit scanline pad (width=1 -> 3 bytes padded to 4).
        let fmt24_be = X11PixelFormat::from_wire(
            24,
            24,
            32,
            true,
            VisualClass::TRUE_COLOR,
            0x00FF_0000,
            0x0000_FF00,
            0x0000_00FF,
        )?;
        let len24 = encode_x11_tile(&[0xFF12_3456], 1, 0, 0, 1, 1, fmt24_be, &mut scratch)
            .ok_or_else(|| "encode_x11_tile 24bpp failed".to_owned())?;
        assert_eq!(len24, 4);
        assert_eq!(scratch, vec![0x12, 0x34, 0x56, 0x00]);

        // Small core X11 server (16 KiB max request): 32-bpp 5000x2 window tiles horizontally.
        let fmt32 = X11PixelFormat::from_wire(
            24,
            32,
            32,
            false,
            VisualClass::TRUE_COLOR,
            0x00FF_0000,
            0x0000_FF00,
            0x0000_00FF,
        )?;
        let chunks = plan_put_image_chunks(5000, 2, fmt32, 16 * 1024);
        assert!(chunks.len() >= 4);
        for &(_, _, tile_w, rows) in &chunks {
            let payload = fmt32.padded_row_bytes(tile_w).unwrap_or(usize::MAX) * rows;
            assert!(payload <= 16 * 1024 - 64);
        }
        Ok(())
    }

    #[test]
    fn test_x11_ps2_16bpp_formats() -> Result<(), String> {
        let pixels = [0xFFFF_0000u32, 0xFF00_FF00, 0xFF00_00FF];
        let mut scratch = Vec::new();

        // PS2 GS 16-bpp RGBA5551 LE (depth 16 -> bit 15 alpha=1) with 32-bit scanline pad.
        let fmt_ps2_16 = X11PixelFormat::from_wire(
            16,
            16,
            32,
            false,
            VisualClass::TRUE_COLOR,
            0x001F,
            0x03E0,
            0x7C00,
        )?;
        let len_ps2_16 = encode_x11_tile(&pixels, 3, 0, 0, 3, 1, fmt_ps2_16, &mut scratch)
            .ok_or_else(|| "encode_x11_tile RGBA5551 failed".to_owned())?;
        assert_eq!(len_ps2_16, 8);
        assert_eq!(
            scratch,
            vec![0x1F, 0x80, 0xE0, 0x83, 0x00, 0xFC, 0x00, 0x00]
        );

        // 15-depth XRGB1555 LE (bit 15 remains 0).
        let fmt_xrgb1555 = X11PixelFormat::from_wire(
            15,
            16,
            32,
            false,
            VisualClass::TRUE_COLOR,
            0x7C00,
            0x03E0,
            0x001F,
        )?;
        let len_1555 = encode_x11_tile(&pixels, 3, 0, 0, 3, 1, fmt_xrgb1555, &mut scratch)
            .ok_or_else(|| "encode_x11_tile XRGB1555 failed".to_owned())?;
        assert_eq!(len_1555, 8);
        assert_eq!(
            scratch,
            vec![0x00, 0x7C, 0xE0, 0x03, 0x1F, 0x00, 0x00, 0x00]
        );

        // 16-bpp RGB565 BE (MSBFirst X11 server).
        let fmt16_be = X11PixelFormat::from_wire(
            16,
            16,
            16,
            true,
            VisualClass::TRUE_COLOR,
            0xF800,
            0x07E0,
            0x001F,
        )?;
        let len_16be = encode_x11_tile(&pixels, 3, 0, 0, 3, 1, fmt16_be, &mut scratch)
            .ok_or_else(|| "encode_x11_tile RGB565 BE failed".to_owned())?;
        assert_eq!(len_16be, 6);
        assert_eq!(scratch, vec![0xF8, 0x00, 0x07, 0xE0, 0x00, 0x1F]);
        Ok(())
    }

    #[test]
    fn test_x11_ps2_32bpp_formats_and_validation() -> Result<(), String> {
        let pixels = [0xFFFF_0000u32, 0xFF00_FF00, 0xFF00_00FF];
        let mut scratch = Vec::new();

        // PS2 GS 32-bpp ABGR8888 LE (depth 32 -> opaque 0xFF top byte).
        let fmt_abgr32 = X11PixelFormat::from_wire(
            32,
            32,
            32,
            false,
            VisualClass::TRUE_COLOR,
            0x0000_00FF,
            0x0000_FF00,
            0x00FF_0000,
        )?;
        let len_abgr = encode_x11_tile(&pixels, 3, 0, 0, 3, 1, fmt_abgr32, &mut scratch)
            .ok_or_else(|| "encode_x11_tile ABGR8888 failed".to_owned())?;
        assert_eq!(len_abgr, 12);
        assert_eq!(
            scratch,
            vec![
                0xFF, 0x00, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0x00, 0xFF, 0xFF
            ]
        );

        // 24-depth / 32-bpp RGBX8888 BE (RGB in top 24 bits, bottom byte remains 0).
        let fmt_rgbx = X11PixelFormat::from_wire(
            24,
            32,
            32,
            true,
            VisualClass::TRUE_COLOR,
            0xFF00_0000,
            0x00FF_0000,
            0x0000_FF00,
        )?;
        let len_rgbx = encode_x11_tile(&[0xFF12_3456], 1, 0, 0, 1, 1, fmt_rgbx, &mut scratch)
            .ok_or_else(|| "encode_x11_tile RGBX8888 failed".to_owned())?;
        assert_eq!(len_rgbx, 4);
        assert_eq!(scratch, vec![0x12, 0x34, 0x56, 0x00]);

        // 32-depth / 32-bpp ARGB8888 LE forces opaque 0xFF alpha even when input top byte is 0.
        let fmt_argb32 = X11PixelFormat::from_wire(
            32,
            32,
            32,
            false,
            VisualClass::TRUE_COLOR,
            0x00FF_0000,
            0x0000_FF00,
            0x0000_00FF,
        )?;
        let len_argb32 = encode_x11_tile(&[0x0012_3456], 1, 0, 0, 1, 1, fmt_argb32, &mut scratch)
            .ok_or_else(|| "encode_x11_tile ARGB8888 failed".to_owned())?;
        assert_eq!(len_argb32, 4);
        assert_eq!(scratch, vec![0x56, 0x34, 0x12, 0xFF]);

        // Reject out-of-range masks, overlapping masks, and invalid depths.
        for (depth, bpp, r, g, b) in [
            (16, 16, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF),
            (16, 16, 0xF800, 0x0FC0, 0x001F),
            (24, 16, 0xF800, 0x07E0, 0x001F),
        ] {
            assert!(
                X11PixelFormat::from_wire(depth, bpp, 32, false, VisualClass::TRUE_COLOR, r, g, b)
                    .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn test_focus_out_then_focus_in_reemits_focus_and_tracks_active_window() -> RistrettoResult<()>
    {
        let vb = VirtualDisplayBackend::new(800, 600);
        let w1 = vb.create_window(WindowConfig {
            width: 320,
            height: 200,
            visible: true,
            ..WindowConfig::default()
        })?;
        let w2 = vb.create_window(WindowConfig {
            width: 320,
            height: 200,
            visible: true,
            ..WindowConfig::default()
        })?;
        // Drain initial creation/visibility events and focus w1.
        let has_focus = AtomicBool::new(false);
        let focused_win = Mutex::new(None);
        handle_x11_focus_in(&vb, &has_focus, &focused_win, w1);
        while vb.poll_event().is_some() {}

        // FocusOut on w1 clears vb focus and emits focused=false.
        handle_x11_focus_out(&vb, &has_focus, &focused_win, w1);
        assert!(!has_focus.load(Ordering::Acquire));
        assert_eq!(vb.focused_window(), None);
        assert_eq!(
            vb.poll_event(),
            Some(DisplayEvent::WindowFocused {
                window: w1,
                focused: false,
            })
        );

        // Returning focus to w1 via FocusIn MUST re-emit focused=true.
        handle_x11_focus_in(&vb, &has_focus, &focused_win, w1);
        assert!(has_focus.load(Ordering::Acquire));
        assert_eq!(vb.focused_window(), Some(w1));
        assert_eq!(
            vb.poll_event(),
            Some(DisplayEvent::WindowFocused {
                window: w1,
                focused: true,
            })
        );

        // Switch focus to w2, then deliver a delayed FocusOut for w1: w2 must remain focused.
        handle_x11_focus_in(&vb, &has_focus, &focused_win, w2);
        while vb.poll_event().is_some() {}
        handle_x11_focus_out(&vb, &has_focus, &focused_win, w1);
        assert!(has_focus.load(Ordering::Acquire));
        assert_eq!(vb.focused_window(), Some(w2));
        assert_eq!(vb.poll_event(), None);

        // Clearing focus for the active window (w2) drops has_focus.
        assert!(clear_x11_focus_if(&focused_win, &has_focus, w2));
        assert!(!has_focus.load(Ordering::Acquire));
        Ok(())
    }
}
