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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fill_rect_normal_clipped_and_empty() {
        let mut pixels = vec![0xFF_00_00_00u32; 10 * 10];

        // Non-positive dimensions are a no-op.
        fill_rect(&mut pixels, 10, 10, 1, 1, 0, 5, 0xFF_FF_00_00);
        fill_rect(&mut pixels, 10, 10, 1, 1, 5, -2, 0xFF_FF_00_00);
        assert!(pixels.iter().all(|&p| p == 0xFF_00_00_00));

        // Completely out-of-bounds rectangles are a no-op.
        fill_rect(&mut pixels, 10, 10, 10, 0, 4, 4, 0xFF_FF_00_00);
        fill_rect(&mut pixels, 10, 10, -5, -5, 4, 4, 0xFF_FF_00_00);
        fill_rect(&mut pixels, 10, 10, 0, 12, 4, 4, 0xFF_FF_00_00);
        assert!(pixels.iter().all(|&p| p == 0xFF_00_00_00));

        // Partially clipped negative/overflowing rectangle fills only visible portion.
        fill_rect(&mut pixels, 10, 10, -2, -1, 4, 3, 0xFF_11_22_33);
        assert_eq!(pixels.first().copied(), Some(0xFF_11_22_33));
        assert_eq!(pixels.get(1).copied(), Some(0xFF_11_22_33));
        assert_eq!(pixels.get(2).copied(), Some(0xFF_00_00_00));
        assert_eq!(pixels.get(10).copied(), Some(0xFF_11_22_33));
        assert_eq!(pixels.get(20).copied(), Some(0xFF_00_00_00));

        fill_rect(&mut pixels, 10, 10, 8, 8, 5, 5, 0xFF_44_55_66);
        assert_eq!(pixels.get(9 * 10 + 9).copied(), Some(0xFF_44_55_66));
        assert_eq!(pixels.get(7 * 10 + 9).copied(), Some(0xFF_00_00_00));

        // Truncated pixel buffer does not panic.
        let mut short = vec![0u32; 5];
        fill_rect(&mut short, 4, 4, 0, 0, 4, 4, 0xFF_AA_BB_CC);
        assert_eq!(short, vec![0xFF_AA_BB_CC; 5]);
    }

    #[test]
    fn test_draw_bevel_raised_and_sunken() {
        let mut raised = vec![0u32; 6 * 6];
        draw_bevel(&mut raised, 6, 6, 1, 1, 4, 4, false);
        // Top-left is light (#FFFFFF), bottom-right is dark (#404040).
        assert_eq!(raised.get(6 + 1).copied(), Some(0xFF_FF_FF_FF));
        assert_eq!(raised.get(6 + 3).copied(), Some(0xFF_FF_FF_FF));
        assert_eq!(raised.get(3 * 6 + 1).copied(), Some(0xFF_FF_FF_FF));
        assert_eq!(raised.get(4 * 6 + 4).copied(), Some(0xFF_40_40_40));
        assert_eq!(raised.get(4 * 6 + 2).copied(), Some(0xFF_40_40_40));
        assert_eq!(raised.get(2 * 6 + 4).copied(), Some(0xFF_40_40_40));
        // Interior untouched.
        assert_eq!(raised.get(2 * 6 + 2).copied(), Some(0));

        let mut sunken = vec![0u32; 6 * 6];
        draw_bevel(&mut sunken, 6, 6, 1, 1, 4, 4, true);
        // Top-left is shadow (#808080), bottom-right is highlight (#FFFFFF).
        assert_eq!(sunken.get(6 + 1).copied(), Some(0xFF_80_80_80));
        assert_eq!(sunken.get(4 * 6 + 4).copied(), Some(0xFF_FF_FF_FF));
    }

    #[test]
    fn test_paint_button_text_field_and_checkbox() {
        let bg = 0xFF_C0_C0_C0;
        let mut pixels = vec![0u32; 20 * 20];
        paint_button(&mut pixels, 20, 20, 2, 2, 10, 8, false, bg);
        assert_eq!(pixels.get(2 * 20 + 2).copied(), Some(0xFF_FF_FF_FF));
        assert_eq!(pixels.get(5 * 20 + 5).copied(), Some(bg));
        assert_eq!(pixels.get(9 * 20 + 11).copied(), Some(0xFF_40_40_40));

        paint_button(&mut pixels, 20, 20, 2, 2, 10, 8, true, bg);
        assert_eq!(pixels.get(2 * 20 + 2).copied(), Some(0xFF_80_80_80));
        assert_eq!(pixels.get(9 * 20 + 11).copied(), Some(0xFF_FF_FF_FF));

        let mut tf_pixels = vec![0u32; 20 * 20];
        paint_text_field(&mut tf_pixels, 20, 20, 1, 1, 12, 8, 0xFF_FF_FF_EE);
        assert_eq!(tf_pixels.get(20 + 1).copied(), Some(0xFF_80_80_80));
        assert_eq!(tf_pixels.get(4 * 20 + 4).copied(), Some(0xFF_FF_FF_EE));
        assert_eq!(tf_pixels.get(8 * 20 + 12).copied(), Some(0xFF_FF_FF_FF));

        let mut cb_unchecked = vec![0u32; 20 * 20];
        paint_checkbox(&mut cb_unchecked, 20, 20, 2, 2, false);
        assert_eq!(cb_unchecked.get(2 * 20 + 2).copied(), Some(0xFF_80_80_80));
        assert_eq!(cb_unchecked.get(7 * 20 + 7).copied(), Some(0xFF_FF_FF_FF));

        let mut cb_checked = vec![0u32; 20 * 20];
        paint_checkbox(&mut cb_checked, 20, 20, 2, 2, true);
        assert_eq!(cb_checked.get(5 * 20 + 5).copied(), Some(0xFF_26_75_BF));
        assert_eq!(cb_checked.get(12 * 20 + 12).copied(), Some(0xFF_26_75_BF));
        assert_eq!(cb_checked.get(3 * 20 + 3).copied(), Some(0xFF_FF_FF_FF));
    }
}
