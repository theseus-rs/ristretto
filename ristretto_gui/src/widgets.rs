//! Pure-Rust software widget painting helpers for heavyweight AWT controls.
//!
//! Paints controls such as Windows `WButtonPeer`, `WLabelPeer`, `WCheckboxPeer`,
//! `WTextFieldPeer`, `WChoicePeer`, `WListPeer`, and `WScrollbarPeer` directly onto a
//! `0xAARRGGBB` window framebuffer.

/// Paints a filled axis-aligned rectangle clipped to `(fb_w, fb_h)`.
#[expect(
    clippy::too_many_arguments,
    reason = "public framebuffer drawing helper takes explicit dimensions, bounds, and color"
)]
pub fn fill_rect(
    pixels: &mut [u32],
    fb_w: u32,
    fb_h: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    argb: u32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(fb_w.cast_signed());
    let y1 = (y + h).min(fb_h.cast_signed());
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = fb_w as usize;
    for row in y0..y1 {
        let base = usize::try_from(row).unwrap_or(0) * stride;
        let start = base + usize::try_from(x0).unwrap_or(0);
        let end = (base + usize::try_from(x1).unwrap_or(0)).min(pixels.len());
        if let Some(span) = pixels.get_mut(start..end) {
            span.fill(argb);
        }
    }
}

/// Paints a 1px raised or sunken 3D bevel border (classic AWT/Win32 control aesthetic).
#[expect(
    clippy::too_many_arguments,
    reason = "public framebuffer drawing helper takes explicit dimensions, bounds, and bevel style"
)]
pub fn draw_bevel(
    pixels: &mut [u32],
    fb_w: u32,
    fb_h: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    sunken: bool,
) {
    let light = if sunken { 0xFF_80_80_80 } else { 0xFF_FF_FF_FF };
    let dark = if sunken { 0xFF_FF_FF_FF } else { 0xFF_40_40_40 };
    fill_rect(pixels, fb_w, fb_h, x, y, w, 1, light);
    fill_rect(pixels, fb_w, fb_h, x, y, 1, h, light);
    fill_rect(pixels, fb_w, fb_h, x, y + h - 1, w, 1, dark);
    fill_rect(pixels, fb_w, fb_h, x + w - 1, y, 1, h, dark);
}

/// Paints a heavyweight AWT button background + bevel.
#[expect(
    clippy::too_many_arguments,
    reason = "public framebuffer drawing helper takes explicit dimensions, bounds, state, and color"
)]
pub fn paint_button(
    pixels: &mut [u32],
    fb_w: u32,
    fb_h: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    pressed: bool,
    bg: u32,
) {
    fill_rect(pixels, fb_w, fb_h, x, y, w, h, bg);
    draw_bevel(pixels, fb_w, fb_h, x, y, w, h, pressed);
}

/// Paints a heavyweight AWT text input box background + sunken bevel.
#[expect(
    clippy::too_many_arguments,
    reason = "public framebuffer drawing helper takes explicit dimensions, bounds, and color"
)]
pub fn paint_text_field(
    pixels: &mut [u32],
    fb_w: u32,
    fb_h: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bg: u32,
) {
    fill_rect(pixels, fb_w, fb_h, x, y, w, h, bg);
    draw_bevel(pixels, fb_w, fb_h, x, y, w, h, true);
}

/// Paints a heavyweight AWT checkbox box + checkmark when `checked`.
pub fn paint_checkbox(pixels: &mut [u32], fb_w: u32, fb_h: u32, x: i32, y: i32, checked: bool) {
    let size = 14;
    fill_rect(pixels, fb_w, fb_h, x, y, size, size, 0xFF_FF_FF_FF);
    draw_bevel(pixels, fb_w, fb_h, x, y, size, size, true);
    if checked {
        fill_rect(
            pixels,
            fb_w,
            fb_h,
            x + 3,
            y + 3,
            size - 6,
            size - 6,
            0xFF_26_75_BF,
        );
    }
}
